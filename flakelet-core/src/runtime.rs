//! The generation manager owns policy and durable state. A runtime owns the
//! interpretation of a service artifact and the processes it runs on this host.
use crate::error::{Error, Result};
use crate::generations::Manifest;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Stable manifest format: runtime-owned names mapped to rooted store paths.
pub type Units = BTreeMap<String, PathBuf>;

#[derive(Debug, Clone, serde::Serialize)]
pub struct UnitState {
    pub unit: String,
    /// ActiveState, e.g. active, inactive, failed.
    pub active: String,
    /// SubState, e.g. running, listening, dead.
    pub sub: String,
}

pub(crate) trait Runtime: Send + Sync {
    fn prepare(&self, _config: &crate::Config) -> Result<()> {
        Ok(())
    }

    /// Interrupted switches can be replayed and the restored service checked.
    fn recover_switches(&self) -> bool {
        false
    }

    /// Validate the artifact and reject conflicts with host-managed jobs.
    fn read_units(&self, name: &str, artifact: &Path) -> Result<Units>;

    /// systemd records the resolved unit and generator paths. Runtimes that
    /// store artifact roots instead must compare the runnable contents.
    fn same_units(&self, old: &Units, new: &Units) -> Result<bool> {
        Ok(old == new)
    }

    /// Names in the manifest must be unique across Flakelet services.
    fn check_conflicts(&self, name: &str, units: &Units, owner: &str, other: &Units) -> Result<()> {
        if let Some(unit) = units.keys().find(|u| other.contains_key(*u)) {
            return Err(Error::UnitConflict {
                service: name.into(),
                unit: unit.clone(),
                owner: owner.into(),
            });
        }
        Ok(())
    }

    /// The manager also calls this in reverse after a failed switch or probe.
    /// An empty map represents an absent generation.
    fn switch(&self, old: &Units, new: &Units) -> Result<()>;
    fn check_health(&self, name: &str, manifest: &Manifest) -> Result<()>;
    fn start(&self, units: &Units, block: bool) -> Result<()>;
    fn remove(&self, units: &Units) -> Result<()>;
    fn states(&self, units: &Units) -> Result<Vec<UnitState>>;

    /// State transfer is optional. Refuse before stopping a service or
    /// writing any imported state if the runtime does not support it.
    fn transfer(&self) -> Result<&dyn Transfer> {
        Err(Error::UnsupportedOperation("service state transfer"))
    }
}

pub(crate) trait Transfer {
    fn stop(&self, units: &Units) -> Result<()>;
    fn load(&self, units: &Units) -> Result<()>;
    fn run_hook(&self, name: &str, unit: &str) -> Result<()>;
}

pub(crate) fn native(_config: &crate::Config) -> Option<Box<dyn Runtime>> {
    #[cfg(target_os = "linux")]
    return Some(Box::new(crate::systemd::Systemd));

    #[cfg(target_os = "macos")]
    return Some(Box::new(crate::launchd::Launchd::new(&_config.runtime_dir)));

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    None
}
