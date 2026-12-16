use super::{
    AgentSpec, ModelId,
    gateway::{self, Registry},
    profiles,
};
use crate::util;
use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::{Arc, OnceLock};

mod query;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Catalogue {
    pub args: &'static [&'static str],
    pub request: Option<StdinRequest>,
    pub decode: fn(Value) -> Result<Models>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StdinRequest {
    pub body: &'static str,
    pub response_id_pointer: Option<&'static str>,
}

pub(crate) type Models = BTreeMap<String, Model>;
type Families = BTreeMap<&'static str, OnceLock<Result<Option<Models>, String>>>;

#[derive(Debug, Clone)]
pub struct ModelCatalogue {
    families: Arc<Families>,
    gateways: Result<&'static Registry, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Model {
    #[serde(skip)]
    pub(crate) route: Option<gateway::Metadata>,
    pub(crate) efforts: Vec<String>,
    pub(crate) context_window: Option<NonZeroU64>,
    #[serde(default)]
    pub(crate) hidden: bool,
    pub(crate) upgrade: Option<Upgrade>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Upgrade {
    pub(crate) model: Option<String>,
    pub(crate) retirement_at: Option<String>,
}

impl Model {
    pub(crate) fn accepts(&self, spec: &AgentSpec, effort: &str) -> bool {
        self.route.as_ref().is_some_and(|route| {
            route.supports(effort).is_none() && spec.profile().gateway_efforts.contains(&effort)
        }) || self.efforts.iter().any(|level| level == effort)
    }
}

impl Default for ModelCatalogue {
    fn default() -> Self {
        static FAMILIES: OnceLock<Arc<Families>> = OnceLock::new();
        Self {
            gateways: Registry::load().map_err(|err| err.to_string()),
            families: Arc::clone(
                FAMILIES.get_or_init(|| {
                    Arc::new(profiles().map(|p| (p.id, OnceLock::new())).collect())
                }),
            ),
        }
    }
}

impl ModelCatalogue {
    fn cli(&self, family: &str) -> Result<Option<&Models>> {
        // OnceLock in std 1.89 stores one parsed response per family for this process.
        // https://doc.rust-lang.org/1.89.0/std/sync/struct.OnceLock.html#method.get_or_init
        let profile = super::profile_for(family).context("unknown catalogue family")?;
        self.families
            .get(family)
            .context("unknown catalogue family")?
            .get_or_init(|| {
                let Some(binary) = util::find_on_path(profile.binary) else {
                    return Ok(None);
                };
                query::models(profile.catalogue, binary.as_std_path())
                    .and_then(|body| {
                        (profile.catalogue.decode)(body).context("invalid catalogue response")
                    })
                    .map(Some)
                    .map_err(|error| format!("{} model catalogue: {error:#}", profile.binary))
            })
            .as_ref()
            .map(Option::as_ref)
            .map_err(|error| anyhow!(error.clone()))
    }

    fn gateways(&self) -> Result<&Registry> {
        self.gateways
            .as_ref()
            .copied()
            .map_err(|err| anyhow!("{err}"))
    }

    pub(crate) fn provider<'a>(&'a self, spec: &'a AgentSpec) -> Result<Option<&'a str>> {
        Ok(match self.gateways()?.resolve(&ModelId::from(spec)) {
            Some(route) => Some(route.root()),
            None => spec.provider(),
        })
    }

    pub(crate) fn lookup(&self, spec: &AgentSpec) -> Result<Option<Model>> {
        let gateways = self.gateways()?;
        let id = ModelId::from(spec);
        if let Some(route) = gateways.resolve(&id) {
            return Ok(gateways
                .metadata(&id, route)?
                .map(|metadata| metadata.model(spec.profile().gateway_efforts)));
        }
        Ok(self
            .cli(spec.family())?
            .context("CLI not installed")?
            .get(spec.model())
            .cloned())
    }

    pub(crate) fn models(&self, profile: &super::families::AgentProfile) -> (Models, Vec<String>) {
        let family = profile.id;
        let mut errors = Vec::new();
        let mut models = Models::new();
        let gateways = match self.gateways() {
            Ok(registry) => registry,
            Err(error) => return (models, vec![error.to_string()]),
        };
        if !gateways
            .routes
            .keys()
            .any(|id| id.family == family && id.model == "*")
        {
            match self.cli(family) {
                Ok(Some(local)) => models.clone_from(local),
                Ok(None) => (),
                Err(error) => errors.push(error.to_string()),
            }
        }
        gateways.overlay(profile, &mut models, &mut errors);
        models.retain(|_, model| !model.hidden);
        errors.sort();
        errors.dedup();
        (models, errors)
    }

    pub(crate) fn check_effort(&self, spec: &AgentSpec) -> Result<()> {
        if spec.effort().is_some() {
            return Ok(());
        }
        let family = spec.family();
        let model = spec.model();
        let entry = self
            .lookup(spec)?
            .filter(|entry| !entry.hidden)
            .with_context(|| format!("model `{family}:{model}` is not listed in the catalogue"))?;
        ensure!(
            entry.efforts.is_empty(),
            "missing effort for `{family}:{model}`"
        );
        Ok(())
    }

    pub(crate) fn context_window(
        &self,
        family: &str,
        model: &str,
        launch: Option<&gateway::Route>,
    ) -> Result<Option<u64>> {
        let gateways = self.gateways()?;
        let id = ModelId {
            family: family.to_owned(),
            model: model.to_owned(),
        };
        let window = match launch {
            Some(route) => gateways.metadata(&id, route)?.and_then(|m| m.context),
            None if gateways.resolve(&id).is_some() => None,
            None => self
                .cli(family)?
                .and_then(|models| models.get(model))
                .filter(|entry| !entry.hidden)
                .and_then(|entry| entry.context_window),
        };
        Ok(window.map(NonZeroU64::get))
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        use crate::store;
        static EMPTY: OnceLock<Registry> = OnceLock::new();
        let raw: BTreeMap<String, Models> =
            store::parse_yaml(include_str!("../test_support/catalogue.yaml")).unwrap();
        Self {
            gateways: Ok(EMPTY.get_or_init(Registry::default)),
            families: profiles()
                .map(|p| {
                    (
                        p.id,
                        OnceLock::from(Ok(Some(raw.get(p.id).expect("fixture family").clone()))),
                    )
                })
                .collect::<BTreeMap<_, _>>()
                .into(),
        }
    }
    #[cfg(test)]
    pub(crate) fn partial_fixture() -> Self {
        use crate::{store, test_support::gateway};
        static REGISTRY: OnceLock<Registry> = OnceLock::new();
        let registry = REGISTRY.get_or_init(|| {
            let via =
                gateway::models(r#"{"data":[{"id":"plain","reasoning":false},{"id":"unknown"}]}"#);
            let routes = format!("pi:plain: {{via: {via}}}\ncodex:unknown: {{via: {via}}}");
            Registry::new(store::parse_yaml(&routes).unwrap())
        });
        Self {
            gateways: Ok(registry),
            ..Self::fixture().with_error("pi")
        }
    }
    #[cfg(test)]
    pub(crate) fn with_error(mut self, family: &str) -> Self {
        *Arc::make_mut(&mut self.families)
            .get_mut(family)
            .expect("fixture family") =
            OnceLock::from(Err(format!("{family} model catalogue: fixture failure")));
        self
    }
}
