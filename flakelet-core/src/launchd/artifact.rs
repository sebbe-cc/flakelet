//! Validate even prebuilt artifacts before changing exports or stopping a job.
//! The Nix renderer is not involved when an operator supplies a store path.
use super::{bounded, check_file, output, root_dir, trusted, PREFIX};
use crate::error::{Error, Result};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(PartialEq)]
pub(super) struct Artifact {
    pub plist: Vec<u8>,
    health: Option<Health>,
    uid: u32,
    gid: u32,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Health {
    argv: [String; 1],
    timeout_seconds: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Job {
    label: String,
    program_arguments: Vec<String>,
    user_name: String,
    group_name: Option<String>,
    #[serde(default)]
    keep_alive: bool,
    #[serde(default)]
    run_at_load: bool,
    #[serde(default)]
    environment_variables: BTreeMap<String, String>,
    working_directory: Option<String>,
    standard_out_path: Option<String>,
    standard_error_path: Option<String>,
}

fn invalid(msg: &str) -> Error {
    Error::Launchd(format!("invalid artifact: {msg}"))
}

fn absolute(path: &str) -> bool {
    path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path[1..].split('/').all(|c| !matches!(c, "" | "." | ".."))
}

fn identifier(value: &str, account: bool) -> bool {
    value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && value.bytes().all(|c| {
            c.is_ascii_alphanumeric() || c == b'_' || (account && matches!(c, b'.' | b'-'))
        })
}

impl Job {
    fn validate(&self, label: &str) -> Result<()> {
        if self.label != label || !(self.keep_alive || self.run_at_load) {
            return Err(invalid("wrong label or no startup policy"));
        }
        if !identifier(&self.user_name, true)
            || self
                .group_name
                .as_deref()
                .is_some_and(|s| !identifier(s, true))
        {
            return Err(invalid("expected explicit account names"));
        }
        if !self.program_arguments.first().is_some_and(|p| absolute(p))
            || self
                .program_arguments
                .iter()
                .any(|arg| arg.chars().any(char::is_control))
        {
            return Err(invalid(
                "expected absolute ProgramArguments executable and plain arguments",
            ));
        }
        if self.environment_variables.iter().any(|(k, v)| {
            k == "_module" || !identifier(k, false) || v.chars().any(char::is_control)
        }) {
            return Err(invalid("unsafe EnvironmentVariables"));
        }
        for path in [
            &self.working_directory,
            &self.standard_out_path,
            &self.standard_error_path,
        ]
        .into_iter()
        .flatten()
        {
            if !absolute(path) {
                return Err(invalid("expected a clean absolute job path"));
            }
        }
        Ok(())
    }
}

/// A link farm points to other Nix store files. A canonical path alone
/// cannot prove a link did not pass through a writable location on the
/// way back into the store. launchd will follow these paths again on exec.
fn member(path: &Path) -> Result<PathBuf> {
    let store = Path::new("/nix/store");
    let unsafe_path = || Error::Launchd(format!("unsafe store member {path:?}"));
    let mut target = path.to_owned();
    'resolve: for _ in 0..40 {
        let mut current = store.to_owned();
        let mut parts = target
            .strip_prefix(store)
            .map_err(|_| unsafe_path())?
            .components();
        while let Some(part) = parts.next() {
            match part {
                Component::Normal(name) => current.push(name),
                Component::ParentDir if current != store => {
                    current.pop();
                    continue;
                }
                _ => return Err(unsafe_path()),
            }
            let meta = fs::symlink_metadata(&current)
                .map_err(Error::io(format!("inspect {current:?}")))?;
            if meta.is_symlink() && meta.uid() == 0 {
                let link =
                    fs::read_link(&current).map_err(Error::io(format!("read {current:?}")))?;
                current.pop();
                target = current.join(link).join(parts.as_path());
                continue 'resolve;
            }
            if !trusted(&meta) || !(meta.is_dir() || meta.is_file()) {
                return Err(unsafe_path());
            }
        }
        if current == store {
            return Err(unsafe_path());
        }
        return Ok(current);
    }
    Err(unsafe_path())
}

fn json(root: &Path, file: &str) -> Result<Value> {
    let path = member(&root.join(file))?;
    let data = fs::read(&path).map_err(Error::io(format!("read {path:?}")))?;
    serde_json::from_slice(&data).map_err(Error::json(format!("parse {file}")))
}

fn executable(value: &str) -> Result<()> {
    let path = Path::new(value);
    if !absolute(value)
        || !["/nix/store", "/bin", "/sbin", "/usr/bin", "/usr/sbin"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
    {
        return Err(Error::Launchd(format!(
            "expected a Nix store or system executable, got {value:?}"
        )));
    }
    if path.starts_with("/nix/store") {
        member(path)?;
    }
    let meta = fs::metadata(path).map_err(Error::io(format!("inspect {value}")))?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 || !trusted(&meta) {
        return Err(Error::Launchd(format!("unsafe executable {value}")));
    }
    Ok(())
}

fn id(value: &str) -> Result<u32> {
    // Darwin's nobody and nogroup have ID -2. Never allow the -1 sentinel.
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|&v| (-2..u32::MAX as i64).contains(&v) && v != -1)
        .map(|v| v as u32)
        .ok_or_else(|| invalid("invalid account ID"))
}

fn identity(job: &Job) -> Result<(u32, u32)> {
    let user_id = |flag: &str| {
        let out = output(Command::new("/usr/bin/id").args([flag, &job.user_name]))?;
        id(out.as_deref().unwrap_or(""))
    };
    let uid = user_id("-u")?;
    let gid = if let Some(group) = &job.group_name {
        let info = output(
            Command::new("/usr/bin/dscacheutil").args(["-q", "group", "-a", "name", group]),
        )?
        .unwrap_or_default();
        id(info
            .lines()
            .find_map(|s| s.strip_prefix("gid: "))
            .ok_or_else(|| invalid("unknown group"))?)?
    } else {
        user_id("-g")?
    };
    Ok((uid, gid))
}

fn metadata(meta: &Value, label: &str) -> Result<()> {
    if meta["version"] != 1
        || meta["system"] != "aarch64-darwin"
        || meta["name"] != label[PREFIX.len()..]
        || !["flake_url", "flake_rev", "settings_hash"]
            .iter()
            .all(|key| meta[key].is_string())
    {
        return Err(invalid(
            "expected version 1, aarch64-darwin, matching name and provenance",
        ));
    }
    Ok(())
}

impl Artifact {
    pub fn load(label: &str, root: &Path) -> Result<Self> {
        if root.parent() != Some(Path::new("/nix/store"))
            || !matches!(root.components().next_back(), Some(Component::Normal(_)))
            || member(root)? != root
        {
            return Err(invalid("expected a Nix store artifact directory"));
        }
        for dir in ["/Library/LaunchDaemons", "/System/Library/LaunchDaemons"] {
            let path = Path::new(dir).join(format!("{label}.plist"));
            if path.symlink_metadata().is_ok() {
                return Err(Error::HostUnitConflict {
                    service: label[PREFIX.len()..].into(),
                    unit: label.into(),
                    path,
                });
            }
        }
        metadata(&json(root, "meta.json")?, label)?;
        if json(root, "state.json")?
            != serde_json::json!({"folders":[], "dump":null, "restore":null})
            || root.join("generators").symlink_metadata().is_ok()
        {
            return Err(invalid("unsupported state transfer or generators"));
        }
        if root.join("exports.json").symlink_metadata().is_ok() {
            let exports = json(root, "exports.json")?;
            if !exports.is_object() || exports.get("state").is_some() {
                return Err(invalid("expected exports without state transfer"));
            }
        }
        let dir = member(&root.join("units"))?;
        if fs::read_dir(&dir)
            .map_err(Error::io("read LaunchDaemons"))?
            .count()
            != 1
        {
            return Err(invalid("expected a single LaunchDaemon"));
        }
        let path = member(&dir.join(format!("{label}.plist")))?;
        // Use the system property-list parser, the same parser launchd uses.
        let raw = output(
            Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-", "--"])
                .arg(&path),
        )?
        .unwrap_or_default();
        let job: Job =
            serde_json::from_str(&raw).map_err(Error::json("decode LaunchDaemon plist"))?;
        job.validate(label)?;
        executable(&job.program_arguments[0])?;
        let (uid, gid) = identity(&job)?;
        if job
            .working_directory
            .as_ref()
            .is_some_and(|path| !Path::new(path).is_dir())
        {
            return Err(invalid("working directory does not exist"));
        }
        for file in [job.standard_out_path, job.standard_error_path]
            .into_iter()
            .flatten()
        {
            let path = Path::new(&file);
            root_dir(path.parent().unwrap(), false)?;
            check_file(path)?;
        }
        let health = if root.join("health.json").symlink_metadata().is_ok() {
            let probe: Health = serde_json::from_value(json(root, "health.json")?)
                .map_err(Error::json("decode health.json"))?;
            if !(1..=60).contains(&probe.timeout_seconds) {
                return Err(invalid("health timeout must be 1..60 seconds"));
            }
            executable(&probe.argv[0])?;
            Some(probe)
        } else {
            None
        };
        let plist = fs::read(&path).map_err(Error::io("read LaunchDaemon plist"))?;
        Ok(Self {
            plist,
            health,
            uid,
            gid,
        })
    }

    pub fn probe(&self) -> Result<()> {
        if let Some(probe) = &self.health {
            let status = bounded(
                Command::new(&probe.argv[0])
                    .current_dir("/")
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                    .gid(self.gid)
                    .uid(self.uid)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null()),
                Duration::from_secs(probe.timeout_seconds),
            )?;
            if !status.success() {
                return Err(Error::Launchd(format!("health probe failed ({status})")));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const WEB: &str = "cc.sebbe.flakelet.web";

    #[test]
    fn metadata_must_target_this_host_and_entry() {
        let mut data = json!({
            "version": 1, "system": "aarch64-darwin", "name": "web",
            "flake_url": "prebuilt:web", "flake_rev": "", "settings_hash": "h"
        });
        metadata(&data, WEB).unwrap();
        assert!(metadata(&data, "cc.sebbe.flakelet.other").is_err());
        data["system"] = json!("aarch64-linux");
        assert!(metadata(&data, WEB).is_err());
    }

    #[test]
    fn recheck_the_job_contract_after_decoding() {
        let job = json!({
            "Label": WEB, "UserName": "_www", "GroupName": "staff",
            "ProgramArguments": ["/bin/sleep", "600"], "RunAtLoad": true
        });
        fn valid(data: Value) -> bool {
            serde_json::from_value::<Job>(data).is_ok_and(|j| j.validate(WEB).is_ok())
        }
        assert!(valid(job.clone()));
        for (key, wrong) in [
            ("Label", json!("com.apple.other")),
            ("UserName", json!("")),
            ("GroupName", json!("-g")),
            ("ProgramArguments", json!([])),
            ("ProgramArguments", json!(["/bin/../tmp/a"])),
            ("WorkingDirectory", json!("relative")),
            ("StandardOutPath", json!("/var/log/a\nb")),
            ("RunAtLoad", json!(false)),
            ("EnvironmentVariables", json!({"bad key":"value"})),
            ("Sockets", json!({})),
            ("Program", json!("/bin/other")),
        ] {
            let mut data = job.clone();
            data[key] = wrong;
            assert!(!valid(data), "{key}");
        }
    }

    #[test]
    fn probe_must_be_one_explicit_executable() {
        assert!(
            serde_json::from_value::<Health>(json!({"argv": [], "timeout_seconds": 1})).is_err()
        );
        assert!(serde_json::from_value::<Health>(
            json!({"argv": ["/bin/sh", "-ec", "cmd"], "timeout_seconds": 1})
        )
        .is_err());
        assert!(executable("/tmp/mutable").is_err());
        assert!(executable("/nix/store/../var/foo").is_err());
        assert_eq!(id("4294967294\n").unwrap(), u32::MAX - 1);
        assert!(id("-1").is_err());
        assert!(id("4294967295").is_err());
    }
}
