pub mod config;
pub mod driver;
pub mod error;
pub mod exports;
pub mod generations;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod launchd;
pub mod lock;
pub mod manager;
pub mod nix;
pub mod runtime;
pub mod settings;
pub mod state;
pub mod svcstate;
#[cfg(target_os = "linux")]
pub mod systemd;
pub mod transfer;

pub use config::Config;
pub use error::{Error, Result};
pub use manager::{CheckOpts, CheckResult, Manager, ServiceStatus, UpdateOpts, UpdateOutcome};
