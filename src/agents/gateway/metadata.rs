use super::super::{catalogue::Model, model_id::check_id, profiles};
use super::Source;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

type Limit = Option<NonZeroU64>;
pub(super) type Inventory = BTreeMap<String, Metadata>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Metadata {
    pub(crate) context: Limit,
    pub(crate) input: Limit,
    pub(crate) output: Limit,
    pub(crate) reasoning: Option<bool>,
    pub(crate) rates: Rates,
    efforts: BTreeMap<&'static str, bool>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Rates {
    pub(crate) input: Option<f64>,
    pub(crate) output: Option<f64>,
    pub(crate) read: Option<f64>,
    pub(crate) write: Option<f64>,
}

impl Metadata {
    pub(crate) fn model(&self, vocabulary: &[&str]) -> Model {
        let efforts = vocabulary
            .iter()
            .filter(|level| self.supports(level) == Some(true))
            .map(|level| (*level).to_owned())
            .collect();
        Model {
            efforts,
            context_window: self.context,
            hidden: false,
            upgrade: None,
            route: Some(self.clone()),
        }
    }

    pub(crate) fn supports(&self, level: &str) -> Option<bool> {
        self.efforts.get(level).copied()
    }
}

// serde_json 1.0.154 handles wire types. Providers differ in units, nesting and field names.
// https://openrouter.ai/docs/api/api-reference/models/get-models
// https://platform.claude.com/docs/en/api/models/list
// https://docs.litellm.ai/docs/proxy/model_management
#[derive(Deserialize)]
pub(super) struct Page {
    data: Vec<Entry>,
    #[serde(default)]
    pub(super) has_more: bool,
    pub(super) last_id: Option<String>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(alias = "model_name")]
    id: String,
    model_info: Option<Value>,
    #[serde(flatten)]
    fields: serde_json::Map<String, Value>,
}

impl Page {
    pub(super) fn append(self, inventory: &mut Inventory, source: Source) -> Result<()> {
        for entry in self.data {
            let id = entry.id;
            check_id(&id)?;
            let info = match entry.model_info {
                Some(value) => value,
                None => Value::Object(entry.fields),
            };
            let metadata = Metadata::parse(&info)?;
            if let Some(prior) = inventory.get_mut(&id) {
                ensure!(source == Source::Litellm, "duplicate gateway model ID");
                prior.reconcile(metadata);
            } else {
                inventory.insert(id, metadata);
            }
        }
        Ok(())
    }
}

impl Metadata {
    // LiteLLM /model/info lists deployments. Only a value shared by every
    // deployment describes the named route before the proxy selects an upstream.
    fn reconcile(&mut self, other: Self) {
        fn agree<T: PartialEq>(value: &mut Option<T>, other: Option<T>) {
            if *value != other {
                *value = None;
            }
        }
        agree(&mut self.context, other.context);
        agree(&mut self.input, other.input);
        agree(&mut self.output, other.output);
        agree(&mut self.reasoning, other.reasoning);
        self.efforts
            .retain(|level, supported| other.efforts.get(level) == Some(supported));
        agree(&mut self.rates.input, other.rates.input);
        agree(&mut self.rates.output, other.rates.output);
        agree(&mut self.rates.read, other.rates.read);
        agree(&mut self.rates.write, other.rates.write);
    }

    fn parse(info: &Value) -> Result<Self> {
        let effort = info
            .pointer("/capabilities/effort")
            .and_then(Value::as_object);
        let support = effort
            .and_then(|v| v.get("supported"))
            .and_then(Value::as_bool);
        let mut listed = BTreeSet::new();
        let mut excluded = BTreeSet::new();
        for (level, capability) in effort.into_iter().flatten() {
            if let Some(enabled) = capability.get("supported").and_then(Value::as_bool) {
                let levels = if enabled { &mut listed } else { &mut excluded };
                levels.insert(level.as_str());
            }
        }
        // Per-level declarations are sparse. Only a list or a blanket denial rules out omissions.
        let exhaustive = match declared_efforts(info)? {
            None => support == Some(false),
            Some(list) => {
                listed = list;
                true
            }
        };
        let reasoning = info
            .get("reasoning")
            .or_else(|| info.get("supports_reasoning"))
            .or_else(|| info.pointer("/capabilities/thinking/supported"))
            .and_then(Value::as_bool)
            .or(support.filter(|enabled| *enabled))
            .or_else(|| {
                info.get("supported_parameters")?
                    .as_array()?
                    .iter()
                    .any(|p| p == "reasoning" || p == "reasoning_effort")
                    .then_some(true)
            })
            .or_else(|| (!listed.is_empty()).then_some(true));
        // One catalogue can serve several CLIs. Resolve each spelling before
        // merging deployments so omissions from complete lists count as denials.
        let efforts = profiles()
            .flat_map(|profile| profile.gateway_efforts)
            .filter_map(|&level| {
                let supported = if excluded.contains(level) {
                    false
                } else if reasoning == Some(false) {
                    level == "off"
                } else if listed.contains(level) {
                    true
                } else {
                    exhaustive.then_some(false)?
                };
                Some((level, supported))
            })
            .collect();
        Ok(Self {
            context: limit(
                info,
                &[
                    "/context_length",
                    "/context_window",
                    "/limit/context",
                    "/top_provider/context_length",
                ],
            )?,
            input: limit(info, &["/max_input_tokens", "/limit/input"])?,
            output: limit(
                info,
                &[
                    "/max_output_tokens",
                    "/top_provider/max_completion_tokens",
                    "/max_tokens",
                    "/limit/output",
                ],
            )?,
            efforts,
            reasoning,
            rates: Rates {
                input: rate(info, "prompt", "input_cost_per_token", "input")?,
                output: rate(info, "completion", "output_cost_per_token", "output")?,
                read: rate(
                    info,
                    "input_cache_read",
                    "cache_read_input_token_cost",
                    "cache_read",
                )?,
                write: rate(
                    info,
                    "input_cache_write",
                    "cache_creation_input_token_cost",
                    "cache_write",
                )?,
            },
        })
    }
}

fn declared_efforts(info: &Value) -> Result<Option<BTreeSet<&str>>> {
    let mut declared = None;
    for field in [
        "supported_effort_levels",
        "reasoning_levels",
        "supported_reasoning_levels",
    ] {
        let Some(value) = info.get(field).filter(|value| !value.is_null()) else {
            continue;
        };
        let levels = if field == "supported_reasoning_levels" {
            value
                .as_array()
                .context("supported_reasoning_levels must be an array")?
                .iter()
                .map(|level| {
                    level
                        .get("effort")
                        .and_then(Value::as_str)
                        .context("supported_reasoning_levels entries require a string effort")
                })
                .collect::<Result<_>>()?
        } else {
            BTreeSet::deserialize(value).with_context(|| format!("invalid {field}"))?
        };
        ensure!(
            declared.as_ref().is_none_or(|prior| prior == &levels),
            "conflicting gateway effort lists"
        );
        declared = Some(levels);
    }
    Ok(declared)
}

fn limit(info: &Value, paths: &[&str]) -> Result<Limit> {
    let Some(value) = paths
        .iter()
        .find_map(|path| info.pointer(path).filter(|v| !v.is_null()))
    else {
        return Ok(None);
    };
    Ok(NonZeroU64::new(
        value.as_u64().context("invalid model token limit")?,
    ))
}

fn rate(info: &Value, router: &str, litellm: &str, dev: &str) -> Result<Option<f64>> {
    let (value, units) = if let Some(value) = info
        .get("pricing")
        .and_then(|p| p.get(router))
        .or_else(|| info.get(litellm))
    {
        (value, 1.0)
    } else if let Some(value) = info.get("cost").and_then(|p| p.get(dev)) {
        (value, 1_000_000.0)
    } else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let amount = if let Some(s) = value.as_str() {
        s.parse::<f64>()?
    } else {
        value.as_f64().context("invalid model price")?
    };
    ensure!(amount.is_finite(), "invalid model price");
    // OpenRouter uses negative prices for variable-rate routers.
    Ok((amount >= 0.0).then_some(amount / units))
}

// https://models.dev/api.json indexes by provider then model. Unqualified IDs are usable
// only when unique: the same model can have different prices at each provider.
pub(super) fn models_dev(body: Value) -> Result<Inventory> {
    #[derive(Deserialize)]
    struct Provider {
        models: BTreeMap<String, Value>,
    }
    let providers: BTreeMap<String, Provider> = serde_json::from_value(body)?;
    let mut result = Inventory::new();
    let mut aliases = BTreeMap::new();
    for (provider, entries) in providers {
        check_id(&provider)?;
        for (id, info) in entries.models {
            check_id(&id)?;
            let model = Metadata::parse(&info)?;
            aliases
                .entry(id.clone())
                .and_modify(|alias| *alias = None)
                .or_insert_with(|| Some(model.clone()));
            result.insert(format!("{provider}/{id}"), model);
        }
    }
    for (id, model) in aliases {
        if let Some(model) = model {
            result.entry(id).or_insert(model);
        }
    }
    Ok(result)
}

#[test]
fn rejects_malformed_or_conflicting_effort_lists() {
    use serde_json::json;

    for (metadata, error) in [
        (json!({"reasoning_levels": [1]}), "invalid reasoning_levels"),
        (
            json!({"reasoning_levels": ["high"], "supported_reasoning_levels": [{"name": "high"}]}),
            "supported_reasoning_levels entries require a string effort",
        ),
        (
            json!({"reasoning_levels": ["high"], "supported_reasoning_levels": [{"effort": "low"}]}),
            "conflicting gateway effort lists",
        ),
    ] {
        let result = Metadata::parse(&metadata).unwrap_err();
        assert!(result.to_string().contains(error), "{result:#}");
    }
}
