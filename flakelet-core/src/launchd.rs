//! Transient system LaunchDaemons. Only a job loaded from our private
//! runtime path belongs to us, even if another job has the expected label.
mod artifact;

use crate::error::{Error, Result};
use crate::generations::Manifest;
use crate::runtime::{Runtime, UnitState, Units};
use artifact::Artifact;
use rustix::process::{kill_process_group, Pid, Signal};
use std::fs;
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const PREFIX: &str = "cc.sebbe.flakelet.";
const LAUNCHCTL: &str = "/bin/launchctl";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

pub(crate) struct Launchd {
    dir: PathBuf,
}

fn trusted(meta: &fs::Metadata) -> bool {
    meta.uid() == 0 && meta.mode() & 0o022 == 0
}

/// Walk from / so we never create a file through an untrusted parent.
/// On Darwin /var is a system symlink to /private/var.
pub(crate) fn ensure_root_dir(path: &Path) -> Result<PathBuf> {
    root_dir(path, true)
}

fn root_dir(path: &Path, create: bool) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Error::Launchd(format!(
            "expected absolute directory {path:?}"
        )));
    }
    let mut dir = PathBuf::from("/");
    for component in path.components().skip(1) {
        let Component::Normal(part) = component else {
            return Err(Error::Launchd(format!("unsafe directory {path:?}")));
        };
        dir.push(part);
        #[cfg(target_os = "macos")]
        if dir == Path::new("/var") {
            dir = root_dir(Path::new("/private/var"), false)?;
        }
        if create {
            match fs::DirBuilder::new().mode(0o755).create(&dir) {
                Ok(()) => (),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
                Err(e) => return Err(Error::io(format!("create {dir:?}"))(e)),
            }
        }
        let meta = fs::symlink_metadata(&dir).map_err(Error::io(format!("inspect {dir:?}")))?;
        if !meta.is_dir() || !trusted(&meta) {
            return Err(Error::Launchd(format!(
                "directory {dir:?} must be root-controlled"
            )));
        }
    }
    Ok(dir)
}

fn check_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && trusted(&meta) => Ok(()),
        Ok(_) => Err(Error::Launchd(format!("unsafe file {path:?}"))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(format!("inspect {path:?}"))(e)),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn boot_session() -> Result<String> {
    output(Command::new("/usr/sbin/sysctl").args(["-n", "kern.bootsessionuuid"]))?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Launchd("missing boot session UUID".into()))
}

/// Never derive the evaluator's identity from a writable cache. Check the
/// live account before creating its home and reject ownership drift.
#[cfg(target_os = "macos")]
pub(crate) fn evaluator(config: &crate::Config) -> Result<(u32, u32)> {
    use rustix::fs::{chown, Gid, Uid};

    let invalid = || Error::Launchd("missing or unsafe Darwin evaluator identity or cache".into());
    let user = config.eval_user.as_deref().ok_or_else(invalid)?;
    let host = config.darwin.as_ref().ok_or_else(invalid)?;
    if user.is_empty()
        || user.starts_with('-')
        || [host.uid, host.gid]
            .iter()
            .any(|id| *id == 0 || *id >= i32::MAX as u32)
    {
        return Err(invalid());
    }
    for (flag, expected) in [("-u", host.uid), ("-g", host.gid)] {
        let value = output(Command::new("/usr/bin/id").args([flag, user]))?;
        if value.as_deref().map(str::trim) != Some(expected.to_string().as_str()) {
            return Err(invalid());
        }
    }
    let dir = &config.cache_dir;
    ensure_root_dir(dir.parent().ok_or_else(invalid)?)?;
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => chown(
            dir,
            Some(Uid::from_raw(host.uid)),
            Some(Gid::from_raw(host.gid)),
        )
        .map_err(|e| Error::io("assign evaluator cache")(e.into()))?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
        Err(e) => return Err(Error::io("create evaluator cache")(e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(Error::io("inspect evaluator cache"))?;
    if !meta.is_dir()
        || (meta.uid(), meta.gid()) != (host.uid, host.gid)
        || meta.mode() & 0o077 != 0
    {
        return Err(invalid());
    }
    Ok((host.uid, host.gid))
}

// Use a separate process group so a script's children cannot outlive a timeout.
// Redirect output to files instead of blocking on a full pipe before wait.
fn bounded(cmd: &mut Command, limit: Duration) -> Result<ExitStatus> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|source| Error::Spawn {
            program: program.clone(),
            source,
        })?;
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().map_err(Error::io("wait for child"))? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Launchd(format!(
                "{program} timed out after {limit:?}"
            )));
        }
        sleep(Duration::from_millis(20));
    }
}

fn output(cmd: &mut Command) -> Result<Option<String>> {
    let mut file = tempfile::tempfile().map_err(Error::io("create command output"))?;
    let fd = || {
        file.try_clone()
            .map_err(Error::io("duplicate command output"))
    };
    let status = bounded(cmd.stdout(fd()?).stderr(fd()?), COMMAND_TIMEOUT)?;
    file.rewind().map_err(Error::io("rewind command output"))?;
    let mut text = String::new();
    file.take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(Error::io("read command output"))?;
    if status.success() {
        Ok(Some(text))
    } else if cmd.get_program() == LAUNCHCTL
        && status.code() == Some(113)
        && text.contains("Could not find service")
    {
        Ok(None)
    } else {
        Err(Error::Command {
            program: cmd.get_program().to_string_lossy().into_owned(),
            args: cmd
                .get_args()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
            stderr: text,
        })
    }
}

/// Ignore fields inside the environment and other nested dictionaries.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        line.strip_prefix('\t')?
            .strip_prefix(key)?
            .strip_prefix(" = ")
    })
}

struct Status {
    state: String,
    pid: Option<u32>,
}

impl Status {
    fn parse(text: &str, path: &Path) -> Result<Self> {
        let found = field(text, "path").unwrap_or("");
        if Path::new(found) != path {
            return Err(Error::Launchd(format!(
                "refusing foreign job loaded from {found:?}, expected {path:?}"
            )));
        }
        Ok(Self {
            state: field(text, "state").unwrap_or("unknown").to_string(),
            pid: field(text, "pid").and_then(|v| v.parse().ok()),
        })
    }

    fn running(&self) -> Option<u32> {
        self.pid.filter(|&pid| pid != 0 && self.state == "running")
    }
}

struct Job {
    label: String,
    path: PathBuf,
}

impl Job {
    fn status(&self) -> Result<Option<Status>> {
        output(Command::new(LAUNCHCTL).args(["print", &format!("system/{}", self.label)]))?
            .map(|s| Status::parse(&s, &self.path))
            .transpose()
    }

    fn unload(&self) -> Result<()> {
        if self.status()?.is_some() {
            output(Command::new(LAUNCHCTL).args(["bootout", &format!("system/{}", self.label)]))?;
            let deadline = Instant::now() + COMMAND_TIMEOUT;
            while self.status()?.is_some() {
                if Instant::now() >= deadline {
                    return Err(Error::Launchd(format!("{} did not stop", self.label)));
                }
                sleep(POLL);
            }
        }
        Ok(())
    }

    fn running_with(&self, artifact: &Artifact) -> Result<bool> {
        Ok(self.status()?.is_some_and(|s| s.running().is_some())
            && fs::read(&self.path).is_ok_and(|s| s == artifact.plist))
    }

    fn install(&self, artifact: &Artifact) -> Result<()> {
        if self.running_with(artifact)? {
            return Ok(());
        }
        self.unload()?;
        let mut file = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())
            .map_err(Error::io("stage launchd plist"))?;
        file.write_all(&artifact.plist)
            .map_err(Error::io("write launchd plist"))?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(Error::io("chmod launchd plist"))?;
        file.persist(&self.path)
            .map_err(|e| Error::io("install launchd plist")(e.error))?;
        output(
            Command::new(LAUNCHCTL)
                .args(["bootstrap", "system"])
                .arg(&self.path),
        )?;
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        self.unload()?;
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove launchd plist")(e)),
        }
    }

    // bootstrap returns before exec. A KeepAlive crash loop must not look
    // healthy just because we observed a transient running process.
    fn ready_pid(&self) -> Result<u32> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first = None;
        while Instant::now() < deadline {
            let pid = self.status()?.and_then(|s| s.running());
            match (pid, first) {
                (Some(pid), None) => first = Some((pid, Instant::now())),
                (Some(pid), Some((old, since))) if pid == old => {
                    if since.elapsed() >= Duration::from_millis(500) {
                        return Ok(pid);
                    }
                }
                (None, None) => (),
                _ => break,
            }
            sleep(POLL);
        }
        Err(Error::Launchd(format!(
            "{} did not stay running",
            self.label
        )))
    }
}

impl Launchd {
    pub(crate) fn new(runtime_dir: &Path) -> Self {
        Self {
            dir: runtime_dir.join("launchd"),
        }
    }

    fn job(&self, label: &str) -> Result<Job> {
        let path = ensure_root_dir(&self.dir)?.join(format!("{label}.plist"));
        check_file(&path)?;
        Ok(Job {
            label: label.to_string(),
            path,
        })
    }

    fn load(&self, units: &Units) -> Result<(Job, Artifact)> {
        let (label, root) = entry(units)?;
        let artifact = Artifact::load(label, root)?;
        let job = self.job(label)?;
        Ok((job, artifact))
    }
}

fn label(name: &str) -> Result<String> {
    if name.len() > 128
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(Error::InvalidServiceName(name.into()));
    }
    Ok(format!("{PREFIX}{name}"))
}

fn entry(units: &Units) -> Result<(&str, &Path)> {
    if units.len() != 1 {
        return Err(Error::Launchd("expected exactly one LaunchDaemon".into()));
    }
    let (key, root) = units.first_key_value().unwrap();
    let name = key
        .strip_prefix(PREFIX)
        .and_then(|key| key.strip_suffix(".plist"))
        .ok_or_else(|| Error::Launchd("invalid LaunchDaemon name".into()))?;
    label(name)?;
    Ok((key.strip_suffix(".plist").unwrap(), root))
}

impl Runtime for Launchd {
    #[cfg(target_os = "macos")]
    fn prepare(&self, config: &crate::Config) -> Result<()> {
        config.prepare_launchd()
    }

    fn recover_switches(&self) -> bool {
        true
    }

    fn read_units(&self, name: &str, artifact: &Path) -> Result<Units> {
        let label = label(name)?;
        Artifact::load(&label, artifact)?;
        self.job(&label)?.status()?;
        Ok(Units::from([(
            format!("{label}.plist"),
            artifact.to_owned(),
        )]))
    }

    fn same_units(&self, old: &Units, new: &Units) -> Result<bool> {
        let (label, root) = entry(old)?;
        let (job, candidate) = self.load(new)?;
        // A probe can change without changing the plist. If the previous
        // artifact is unavailable, take the normal activation path.
        Ok(label == job.label
            && Artifact::load(label, root).is_ok_and(|previous| previous == candidate)
            && job.running_with(&candidate)?)
    }

    fn switch(&self, old: &Units, new: &Units) -> Result<()> {
        if new.is_empty() {
            return self.remove(old);
        }
        let (job, artifact) = self.load(new)?;
        if !old.is_empty() && entry(old)?.0 != job.label {
            return Err(Error::Launchd(
                "cannot switch between different labels".into(),
            ));
        }
        job.install(&artifact)
    }

    fn check_health(&self, name: &str, manifest: &Manifest) -> Result<()> {
        let (job, artifact) = self.load(&manifest.units)?;
        if job.label != label(name)? || entry(&manifest.units)?.1 != manifest.artifact {
            return Err(Error::Launchd("inconsistent launchd generation".into()));
        }
        let pid = job.ready_pid()?;
        artifact.probe()?;
        if job.status()?.and_then(|s| s.running()) != Some(pid) {
            return Err(Error::Launchd(format!("{} exited during probe", job.label)));
        }
        Ok(())
    }

    fn start(&self, units: &Units, _block: bool) -> Result<()> {
        self.switch(&Units::new(), units)
    }

    fn remove(&self, units: &Units) -> Result<()> {
        if !units.is_empty() {
            self.job(entry(units)?.0)?.remove()?;
        }
        Ok(())
    }

    fn states(&self, units: &Units) -> Result<Vec<UnitState>> {
        let name = entry(units)?.0;
        let (active, sub) = match self.job(name)?.status()? {
            Some(info) if info.running().is_some() => ("active", info.state),
            Some(info) => ("failed", info.state),
            None => ("failed", "unloaded".into()),
        };
        Ok(vec![UnitState {
            unit: name.to_string(),
            active: active.into(),
            sub,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_scoped_job_is_valid() {
        let runtime = Launchd::new(Path::new("/var/lib/flakelet-runtime"));
        assert!(runtime.recover_switches());
        assert!(runtime.transfer().is_err());
        assert!(runtime
            .read_units("demo", Path::new("/tmp/example"))
            .is_err());
        let mut units = Units::new();
        assert!(entry(&units).is_err());
        units.insert(
            "cc.sebbe.flakelet.web.plist".into(),
            "/nix/store/web".into(),
        );
        assert_eq!(entry(&units).unwrap().0, "cc.sebbe.flakelet.web");
        units.insert("other".into(), "/nix/store/web".into());
        assert!(entry(&units).is_err());
        for name in ["..", "web.plist", "../host", "", "_root", "n\n"] {
            assert!(label(name).is_err());
        }
    }

    #[test]
    fn print_must_identify_the_managed_plist_and_top_level_pid() {
        let own = Path::new("/private/var/lib/foo/job.plist");
        let body = "\tpath = /private/var/lib/foo/job.plist\n\tstate = running\n\tpid = 42\n";
        assert_eq!(Status::parse(body, own).unwrap().running(), Some(42));
        assert!(Status::parse(body, Path::new("/another/job.plist")).is_err());
        assert!(Status::parse(
            "\tstate = running\n\t\tpath = /private/var/lib/foo/job.plist",
            own
        )
        .is_err());
        let dead = "\tpath = /private/var/lib/foo/job.plist\n\t\tstate = running\n\tstate = waiting\n\tpid = 3";
        assert_eq!(Status::parse(dead, own).unwrap().running(), None);
    }

    #[test]
    fn root_directories_refuse_writable_parents_before_creation() {
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let child = tmp.path().join("child");
        assert!(ensure_root_dir(&child).is_err());
        assert!(!child.exists());
        assert!(ensure_root_dir(Path::new("relative")).is_err());
        assert!(ensure_root_dir(Path::new("/../bad")).is_err());
    }

    #[test]
    fn subprocesses_are_bounded() {
        let err = bounded(Command::new("sleep").arg("5"), Duration::from_millis(50)).unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }
}
