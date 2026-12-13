//! One launchd job receives both host changes (RunAtLoad) and calendar ticks.
//! Keep the last applied definition separate from generation provenance so
//! an ordinary tick cannot undo an operator's rollback or a manual install.
use super::*;
use crate::config::Schedule;
use serde::Deserialize;

#[derive(Default, Deserialize, Serialize)]
struct HostState {
    session: String,
    applied: BTreeMap<String, Applied>,
}

#[derive(Deserialize, Serialize)]
struct Applied {
    fingerprint: String,
    minute: u64,
}

impl Applied {
    fn due(&self, desired: &Schedule, now: u64) -> bool {
        let period = desired.period_minutes;
        let slot = |minute: u64| minute.saturating_sub(desired.offset_minutes) / period;
        self.fingerprint != desired.fingerprint || (period != 0 && slot(now) > slot(self.minute))
    }
}

impl Manager {
    #[cfg(target_os = "macos")]
    pub fn sync_host(&self) -> Result<bool> {
        self.sync_at(&crate::launchd::boot_session()?, unix_time() / 60)
    }

    fn sync_at(&self, session: &str, minute: u64) -> Result<bool> {
        let host = self
            .config
            .darwin
            .as_ref()
            .ok_or(Error::UnsupportedOperation(
                "host-sync without a Darwin module configuration",
            ))?;
        if host.services.keys().ne(self.config.services.keys()) {
            return Err(Error::Launchd(
                "host schedules do not match services".into(),
            ));
        }
        for (name, schedule) in &host.services {
            validate_name(name)?;
            if !matches!(schedule.period_minutes, 0 | 1 | 60 | 1440)
                || schedule.offset_minutes >= schedule.period_minutes.max(1)
            {
                return Err(Error::Launchd(format!("invalid schedule for {name}")));
            }
        }
        self.runtime()?;
        let dir = &self.config.state_dir;
        // launchd serializes deliveries of a label. Also exclude a concurrent
        // manual host-sync. Individual updates still take the runtime lock.
        let _lock = lock::acquire(&dir.join("host.lock"), true, false, "host-sync")?;
        let path = dir.join("host.json");
        let mut state: HostState = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).map_err(Error::json("read host state"))?,
            Err(e) if e.kind() == ErrorKind::NotFound => HostState::default(),
            Err(e) => return Err(Error::io("read host state")(e)),
        };
        // Never start a withdrawn declaration during recovery.
        for name in self.reconcile()? {
            eprintln!("{name}: removed");
        }
        let previous_count = state.applied.len();
        state
            .applied
            .retain(|name, _| host.services.contains_key(name));
        if state.session != session {
            let (restored, failures) = self.boot()?;
            if !failures.is_empty() {
                for (name, error) in failures {
                    eprintln!("{name}: restore failed: {error}");
                }
                return Ok(false);
            }
            let first_install = state.session.is_empty() && restored.is_empty();
            state.session = session.into();
            for record in state.applied.values_mut() {
                record.minute = minute;
            }
            write_json_atomic(&path, &state)?;
            // A reboot never depends on credentials, the evaluator or network.
            // Defer changes made while powered down until the next tick.
            if !first_install {
                return Ok(true);
            }
        } else if previous_count != state.applied.len() {
            write_json_atomic(&path, &state)?;
        }

        let mut success = true;
        for (name, schedule) in &host.services {
            let current = State::load(&self.state_path(name))?;
            if current.disabled.is_some() {
                continue;
            }
            if current.pending.is_none()
                && (current.generation.is_some() || current.hold.is_some())
                && state
                    .applied
                    .get(name)
                    .is_some_and(|last| !last.due(schedule, minute))
            {
                continue;
            }
            let opts = UpdateOpts {
                by: By::Unit {
                    unit: "flakelet-host".into(),
                },
                offline_fallback: true,
                ..Default::default()
            };
            match self.update(name, opts) {
                Ok(UpdateOutcome::Updated { generation }) => {
                    eprintln!("{name}: activated {generation}")
                }
                Ok(UpdateOutcome::UpToDate) => (),
                Ok(UpdateOutcome::Disabled { .. }) => continue,
                Ok(UpdateOutcome::Held { reason } | UpdateOutcome::RolledBack { reason }) => {
                    eprintln!("{name}: held: {reason}");
                    success = false;
                }
                Ok(UpdateOutcome::Degraded { reason }) => {
                    eprintln!("{name}: offline: {reason}");
                    success = false;
                    continue;
                }
                Err(error) => {
                    eprintln!("{name}: update failed: {error}");
                    success = false;
                    continue;
                }
            }
            state.applied.insert(
                name.clone(),
                Applied {
                    fingerprint: schedule.fingerprint.clone(),
                    minute,
                },
            );
            write_json_atomic(&path, &state)?;
        }
        Ok(success)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DarwinHost;
    use crate::manager::tests::manager;

    fn schedule(period: u64, offset: u64) -> Schedule {
        Schedule {
            fingerprint: "a".into(),
            period_minutes: period,
            offset_minutes: offset,
        }
    }

    #[test]
    fn ticks_are_coalesced_and_changes_ignore_the_clock() {
        let last = Applied {
            fingerprint: "a".into(),
            minute: 1442,
        };
        assert!(!last.due(&schedule(0, 0), 9999));
        assert!(!last.due(&schedule(1, 0), 1442));
        assert!(last.due(&schedule(1, 0), 1443));
        assert!(!last.due(&schedule(1440, 5), 1444));
        assert!(last.due(&schedule(1440, 5), 1445));
        assert!(last.due(&schedule(60, 0), 1666));
        let mut changed = schedule(0, 0);
        changed.fingerprint = "b".into();
        assert!(last.due(&changed, 1442));
    }

    #[test]
    fn concurrent_sync_cannot_enter_and_invalid_schedules_fail_before_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = manager(tmp.path());
        mgr.config.darwin = Some(DarwinHost {
            uid: 470,
            gid: 470,
            services: BTreeMap::new(),
        });
        let guard =
            lock::acquire(&mgr.config.state_dir.join("host.lock"), true, true, "test").unwrap();
        assert!(matches!(
            mgr.sync_at("boot", 10),
            Err(Error::LockHeld { .. })
        ));
        drop(guard);
        assert!(mgr.sync_at("boot", 10).unwrap());
        mgr.config
            .services
            .insert("web".into(), ServiceConfig::default());
        mgr.config
            .darwin
            .as_mut()
            .unwrap()
            .services
            .insert("web".into(), schedule(60, 60));
        assert!(matches!(mgr.sync_at("boot", 11), Err(Error::Launchd(_))));
        assert!(!mgr.service_dir("web").exists());
    }
}
