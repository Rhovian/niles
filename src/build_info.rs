pub(crate) const VERSION: &str = env!("NILES_BUILD_VERSION");
pub(crate) const GIT_HASH: &str = env!("NILES_BUILD_GIT_HASH");
pub(crate) const BUILD_TIMESTAMP: &str = env!("NILES_BUILD_TIMESTAMP");
pub(crate) const BUILD_HEAD_TIMESTAMP: &str = env!("NILES_BUILD_HEAD_TIMESTAMP");
pub(crate) const FEATURES: &str = env!("NILES_BUILD_FEATURES");
pub(crate) const CLAP_VERSION: &str = concat!(
    env!("NILES_BUILD_VERSION"),
    " (",
    env!("NILES_BUILD_GIT_HASH"),
    ", built ",
    env!("NILES_BUILD_TIMESTAMP"),
    ", features: ",
    env!("NILES_BUILD_FEATURES"),
    ")"
);

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct Build {
    version: String,
    git_hash: String,
    built_at: String,
    head_time: String,
    features: String,
}

pub(crate) fn current() -> Build {
    Build {
        version: VERSION.into(),
        git_hash: GIT_HASH.into(),
        built_at: BUILD_TIMESTAMP.into(),
        head_time: BUILD_HEAD_TIMESTAMP.into(),
        features: FEATURES.into(),
    }
}
