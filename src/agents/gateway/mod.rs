use super::catalogue::Models;
use super::{AgentSpec, ModelId};
use crate::telemetry::Usage;
use crate::util;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::OnceLock;
use url::Url;

mod metadata;
mod reader;
pub(crate) use metadata::Metadata;
use reader::Snapshot;

pub(crate) type Routes = BTreeMap<ModelId, Route>;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    #[serde(deserialize_with = "endpoint", serialize_with = "write_endpoint")]
    via: Url,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "key_name"
    )]
    pub(crate) key_env: Option<String>,
    #[serde(default)]
    pub(crate) billing: Billing,
    #[serde(default)]
    catalogue: Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Billing {
    #[default]
    Subscription,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Source {
    #[default]
    Models,
    Anthropic,
    Litellm,
    ModelsDev,
}

// url 2.5.9 parses URL syntax. A launch needs an HTTP prefix safe to print and append paths to.
// https://docs.rs/url/2.5.9/url/struct.Url.html#method.parse
fn endpoint<'de, D: Deserializer<'de>>(input: D) -> Result<Url, D::Error> {
    let mut url = Url::deserialize(input)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(D::Error::custom(
            "via requires an HTTP(S) URL without credentials, query or fragment",
        ));
    }
    let path = url.path().trim_end_matches('/');
    let root = path
        .strip_suffix("/v1")
        .map_or_else(|| path.to_owned(), str::to_owned);
    url.set_path(root.trim_end_matches('/'));
    Ok(url)
}

// Persist the API URL so another read strips exactly the same final version segment.
fn write_endpoint<S: serde::Serializer>(url: &Url, out: S) -> Result<S::Ok, S::Error> {
    out.collect_str(&format_args!("{}/v1", url.as_str().trim_end_matches('/')))
}

fn key_name<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    let name = String::deserialize(input)?;
    if !util::shell_identifier(&name) {
        return Err(D::Error::custom("key_env requires a shell identifier"));
    }
    Ok(Some(name))
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Debug)]
struct CatalogueKey(Url, Source, Option<String>);

impl Route {
    fn catalogue_key(&self) -> CatalogueKey {
        CatalogueKey(self.via.clone(), self.catalogue, self.key_env.clone())
    }

    pub(crate) fn authorize(&self, agent: &str) -> Result<()> {
        let id = ModelId::from(&AgentSpec::parse(agent)?);
        ensure!(
            Registry::load()?.resolve(&id) == Some(self),
            "gateway route changed for {id}, start a new session"
        );
        Ok(())
    }

    pub(crate) fn key(name: &str) -> Result<String> {
        let value = env::var(name).with_context(|| format!("missing gateway key in {name}"))?;
        ensure!(!value.is_empty(), "empty gateway key in {name}");
        Ok(value)
    }

    pub(crate) fn root(&self) -> &str {
        self.via.as_str().trim_end_matches('/')
    }

    pub(super) fn api(&self) -> String {
        format!("{}/v1", self.root())
    }
}

fn routes() -> Result<Routes> {
    use crate::config::user;
    Ok(user::FileConfig::load(&user::path()?)?.routes)
}

pub(crate) fn diagnose() -> Result<()> {
    let mut checked = BTreeSet::new();
    for route in routes()?.into_values() {
        if checked.insert(route.via.clone()) {
            let endpoint = route.root();
            match route.probe() {
                Ok(status) => println!("gateway {endpoint}: reachable (HTTP {status})"),
                Err(error) => println!("gateway {endpoint}: unreachable ({error:#})"),
            }
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
pub(super) struct Registry {
    pub(super) routes: Routes,
    sources: BTreeMap<CatalogueKey, OnceLock<Result<Snapshot, String>>>,
}

impl Registry {
    // Like CLI discovery, fetch once per command. std 1.89 OnceLock caches a single
    // result, so models and families sharing an endpoint use the same cell.
    pub(super) fn load() -> Result<&'static Self> {
        static REGISTRY: OnceLock<Result<Registry, String>> = OnceLock::new();
        REGISTRY
            .get_or_init(|| routes().map(Self::new).map_err(|err| format!("{err:#}")))
            .as_ref()
            .map_err(|err| anyhow::anyhow!("{err}"))
    }

    pub(super) fn new(routes: Routes) -> Self {
        let sources = routes
            .values()
            .map(|route| (route.catalogue_key(), OnceLock::new()))
            .collect();
        Self { routes, sources }
    }

    pub(super) fn resolve(&self, id: &ModelId) -> Option<&Route> {
        self.routes.get(id).or_else(|| {
            self.routes.iter().find_map(|(key, route)| {
                (key.family == id.family && key.model == "*").then_some(route)
            })
        })
    }

    fn inventory(&self, route: &Route) -> Result<&Snapshot> {
        self.sources
            .get(&route.catalogue_key())
            .context("unknown gateway")?
            .get_or_init(|| {
                route
                    .read(reader::fallback)
                    .map_err(|err| format!("gateway {} catalogue: {err:#}", route.root()))
            })
            .as_ref()
            .map_err(|err| anyhow::anyhow!("{err}"))
    }

    pub(super) fn overlay(
        &self,
        profile: &super::families::AgentProfile,
        models: &mut Models,
        errors: &mut Vec<String>,
    ) {
        let family = profile.id;
        let vocabulary = profile.gateway_efforts;
        for (id, route) in self.routes.iter().filter(|(id, _)| id.family == family) {
            if id.model != "*" {
                models.remove(&id.model);
            }
            let inventory = match self.inventory(route) {
                Ok(value) => value,
                Err(err) => {
                    errors.push(err.to_string());
                    continue;
                }
            };
            if id.model == "*" {
                for (name, metadata) in inventory.models.iter() {
                    if !self.routes.contains_key(&ModelId {
                        family: family.to_owned(),
                        model: name.clone(),
                    }) {
                        models.insert(name.clone(), metadata.model(vocabulary));
                    }
                }
            } else if let Some(metadata) = inventory.get(&id.model) {
                models.insert(id.model.clone(), metadata.model(vocabulary));
            }
        }
    }

    pub(super) fn metadata(&self, id: &ModelId, route: &Route) -> Result<Option<&Metadata>> {
        if self.resolve(id) != Some(route) {
            return Ok(None);
        }
        Ok(self.inventory(route)?.get(&id.model))
    }
}

// Only the current user configuration can authorize a network request. A recorded
// route cannot cause an archived or redirected session to be priced at another URL.
pub(crate) fn estimate(agent: &str, route: &Route, usage: &Usage) -> Result<Option<f64>> {
    let id = ModelId::from(&AgentSpec::parse(agent)?);
    let Some(metadata) = Registry::load()?.metadata(&id, route)? else {
        return Ok(None);
    };
    if usage.total_tokens()? == 0 {
        return Ok(None);
    }
    let rates = &metadata.rates;
    let mut total = 0.0;
    let counts = [
        (usage.input_tokens, rates.input),
        (usage.output_tokens, rates.output),
        (usage.cache_read_tokens, rates.read),
    ];
    for (count, rate) in counts
        .into_iter()
        .chain(usage.cache_write_tokens.map(|n| (n, rates.write)))
    {
        if count == 0 {
            continue;
        }
        let Some(price) = rate else { return Ok(None) };
        total += price * count as f64;
    }
    ensure!(total.is_finite(), "gateway estimate overflow");
    Ok(Some(total))
}
