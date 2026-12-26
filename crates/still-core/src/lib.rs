//! No GTK, since the player service would load it.

pub mod bus;
pub mod cache;
mod cachesrc;
pub mod engine;
pub mod mpris;
pub mod protocol;
pub mod retry;
pub mod update;

use std::sync::OnceLock;

use tokio::runtime::Runtime;

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Runtime::new().expect("failed to start tokio runtime"))
}

pub fn local_timezone() -> String {
    let id = glib::TimeZone::local().identifier();
    if id.is_empty() || id.starts_with(':') || id.starts_with('/') {
        "UTC".into()
    } else {
        id.to_string()
    }
}
