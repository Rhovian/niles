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
