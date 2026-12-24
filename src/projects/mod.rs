pub mod explorer;
pub(crate) mod lifecycle;
#[cfg(feature = "remote")]
pub(crate) mod navigation;
pub(crate) mod onboard;
pub(crate) mod ownership;
pub(crate) mod panels;
pub mod prune;
mod register;
pub(crate) mod registry;
mod rows;
mod snapshot;
pub(crate) mod status;
#[cfg(feature = "remote")]
pub(crate) mod telemetry;
mod windows;
