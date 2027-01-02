//! Everything Coupler knows that is not D-Bus, hidraw or drawing: where
//! files live, the config, the device model, the merge of every source into
//! one list (`yard`), the headset's and the key lights' protocols, the
//! history store, the socket protocol and the bar lines.

pub mod alert;
pub mod bar;
pub mod calls;
pub mod camera;
pub mod config;
pub mod config_edit;
pub mod deck;
pub mod drives;
pub mod elgato;
pub mod follow;
pub mod forecast;
pub mod headset;
pub mod mm700;
pub mod model;
pub mod paths;
pub mod phones;
pub mod protocol;
pub mod sources;
pub mod store;
pub mod time;
pub mod transport;
pub mod waybar;
pub mod yard;

pub use bar_anchor::{Anchor, Edge};

/// This build: the version, and the commit it was built from when known.
pub fn version() -> String {
    match env!("COUPLER_COMMIT") {
        "" => env!("CARGO_PKG_VERSION").into(),
        commit => format!("{} ({commit})", env!("CARGO_PKG_VERSION")),
    }
}

/// Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
