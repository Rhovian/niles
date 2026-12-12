use super::metadata::{self, Inventory, Page};
use super::{Metadata, Route, Source};
use anyhow::{Context, Result, ensure};
use isahc::config::{Configurable, RedirectPolicy};
use isahc::{Body, Request, Response, http::StatusCode};
use serde::de::DeserializeOwned;
use std::borrow::Cow;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

fn get(url: &Url, auth: Option<&Route>) -> Result<Response<Body>> {
    let mut request = Request::get(url.as_str())
        .timeout(Duration::from_secs(5))
        .redirect_policy(RedirectPolicy::None);
    if let Some(route) = auth {
        if route.catalogue == Source::Anthropic {
            request = request.header("anthropic-version", "2023-06-01");
        }
        if let Some(name) = &route.key_env {
            let key = Route::key(name)?;
            request = if route.catalogue == Source::Anthropic {
                request.header("x-api-key", key)
            } else {
                request.header("authorization", format!("Bearer {key}"))
            };
        }
    }
    Ok(isahc::send(request.body(())?)?)
}

fn decode<T: DeserializeOwned>(response: Response<Body>) -> Result<T> {
    ensure!(
        response.status().is_success(),
        "catalogue returned HTTP {}",
        response.status()
    );
    const MAX: u64 = 32 * 1024 * 1024;
    let mut bytes = Vec::new();
    response.into_body().take(MAX + 1).read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= MAX,
        "catalogue exceeds 32 MiB"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub(super) models: Cow<'static, Inventory>,
    unlisted: Option<Metadata>,
}

impl Snapshot {
    pub(super) fn get(&self, id: &str) -> Option<&Metadata> {
        self.models.get(id).or(self.unlisted.as_ref())
    }
}

impl Route {
    fn catalogue_url(&self) -> Result<Url> {
        let path = match self.catalogue {
            Source::Litellm => "/model/info",
            Source::Anthropic | Source::Models | Source::ModelsDev => "/v1/models",
        };
        Ok(Url::parse(&format!("{}{path}", self.root()))?)
    }

    pub(super) fn probe(&self) -> Result<StatusCode> {
        Ok(get(&self.catalogue_url()?, None)?.status())
    }

    pub(super) fn read(
        &self,
        reference: impl FnOnce() -> Result<Cow<'static, Inventory>>,
    ) -> Result<Snapshot> {
        // A reference dataset cannot disprove a gateway's private alias.
        let fallback = || {
            reference().map(|models| Snapshot {
                models,
                unlisted: Some(Metadata::default()),
            })
        };
        if self.catalogue == Source::ModelsDev {
            return fallback();
        }
        let mut url = self.catalogue_url()?;
        let mut inventory = Inventory::new();
        // isahc 1.8.3 sends one request. Anthropic's list uses last_id as after_id.
        // https://docs.rs/isahc/1.8.3/isahc/fn.send.html
        // https://platform.claude.com/docs/en/api/models/list
        for page_number in 0..100 {
            let response = get(&url, Some(self))?;
            if page_number == 0
                && self.catalogue == Source::Models
                && matches!(
                    response.status(),
                    StatusCode::NOT_FOUND
                        | StatusCode::METHOD_NOT_ALLOWED
                        | StatusCode::NOT_IMPLEMENTED
                )
            {
                return fallback();
            }
            let page: Page = decode(response)?;
            if !page.has_more {
                page.append(&mut inventory, self.catalogue)?;
                return Ok(Snapshot {
                    models: Cow::Owned(inventory),
                    unlisted: None,
                });
            }
            let cursor = page
                .last_id
                .as_deref()
                .context("catalogue missing last_id")?;
            url.query_pairs_mut()
                .clear()
                .append_pair("after_id", cursor);
            page.append(&mut inventory, self.catalogue)?;
        }
        anyhow::bail!("catalogue exceeds 100 pages")
    }
}

pub(super) fn fallback() -> Result<Cow<'static, Inventory>> {
    static DATA: OnceLock<Result<Inventory, String>> = OnceLock::new();
    let fetch = || -> Result<Inventory> {
        let url = Url::parse("https://models.dev/api.json")?;
        metadata::models_dev(decode(get(&url, None)?)?)
    };
    DATA.get_or_init(|| fetch().map_err(|err| format!("models.dev: {err:#}")))
        .as_ref()
        .map(Cow::Borrowed)
        .map_err(|error| anyhow::anyhow!("{error}"))
}

#[test]
fn missing_catalogue_uses_only_unambiguous_reference_prices() {
    use crate::test_support::gateway;
    let via = gateway::pages(&[("/v1/models", 404, "")]);
    let route: Route = serde_json::from_value(serde_json::json!({"via":via})).unwrap();
    let data = route
        .read(|| {
            let prices = metadata::models_dev(serde_json::json!({
                "one":{"models":{"shared":{"cost":{"input":4}},"private":{"cost":{"output":7}}}},
                "two":{"models":{"shared":{"cost":{"input":9}}}}
            }))?;
            Ok(Cow::Owned(prices))
        })
        .unwrap();
    assert!(!data.models.contains_key("shared"));
    assert!(data.get("unlisted-alias").unwrap().rates.input.is_none());
    assert_eq!(data.get("one/shared").unwrap().rates.input, Some(0.000004));
    assert_eq!(data.get("private").unwrap().rates.output, Some(0.000007));
}
