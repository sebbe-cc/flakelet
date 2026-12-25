//! All units of an entry are stopped and started as a whole. Without
//! per-unit diffing sockets, timers and their services never mix
//! generations and a stale `failed` state cannot survive a switch.
//! The exception is `X-RestartIfChanged=false`, for units whose running
//! instances must drain (build agents).
use crate::error::{Error, Result};
use crate::generations::Manifest;
use crate::runtime::{Runtime, Transfer};
// Preserve the original public paths for library users.
pub use crate::runtime::{UnitState, Units};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUNTIME_UNIT_DIR: &str = "/run/systemd/system";
const GENERATOR_DIR: &str = "/run/systemd/system-generators";
/// Drop-ins are linked below /run, where the OS reads them next to the
/// host's own files in /etc and nothing survives a reboot without flakelet.
const RUN_DIR: &str = "/run";
const PROFILES: &str = "flakelet/profiles";
const TMPFILES: &str = "tmpfiles.d";
const DROPIN_DIRS: &[&str] = &[PROFILES, "polkit-1/rules.d", TMPFILES];
/// The one tree of all service profiles; the host puts it on PATH.
const PROFILE: &str = "/run/flakelet/sw";

pub(crate) struct Systemd;

impl Runtime for Systemd {
    fn read_units(&self, name: &str, artifact: &Path) -> Result<Units> {
        read_units(name, artifact)
    }

    fn switch(&self, old: &Units, new: &Units) -> Result<()> {
        switch(old, new)
    }

    fn check_health(&self, name: &str, manifest: &Manifest) -> Result<()> {
        health_check_run(name, &manifest.units)
    }

    fn start(&self, units: &Units, block: bool) -> Result<()> {
        start(units, block)
    }

    fn remove(&self, units: &Units) -> Result<()> {
        remove(units)
    }

    fn states(&self, units: &Units) -> Result<Vec<UnitState>> {
        states(units)
    }

    fn transfer(&self) -> Result<&dyn Transfer> {
        Ok(self)
    }
}

impl Transfer for Systemd {
    fn stop(&self, units: &Units) -> Result<()> {
        stop(units)
    }

    fn load(&self, units: &Units) -> Result<()> {
        load(units)
    }

    fn run_hook(&self, name: &str, unit: &str) -> Result<()> {
        if !start_oneshot(unit)? {
            return Err(Error::OneshotFailed {
                service: name.into(),
                unit: unit.into(),
            });
        }
        Ok(())
    }
}

const UNIT_TYPES: &[&str] = &["service", "socket", "target", "timer", "path"];

/// Unit dirs owned by the host; a runtime symlink would silently shadow them.
const HOST_UNIT_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// Enforce the service contract on unit names before anything is activated:
/// names start with the entry name, only the supported unit types, and no
/// shadowing of units the host already owns.
fn validate_units(name: &str, units: &Units, host_dirs: &[PathBuf]) -> Result<()> {
    for unit in units.keys() {
        let ok = unit
            .rsplit_once('.')
            .is_some_and(|(base, suffix)| match suffix {
                _ if !UNIT_TYPES.contains(&suffix) => false,
                _ => {
                    // `prefix` or `prefix@instance`, prefix being name or name-*
                    let prefix = base.split_once('@').map_or(base, |(p, _)| p);
                    base.matches('@').count() <= 1
                        && (prefix == name || prefix.starts_with(&format!("{name}-")))
                }
            });
        if !ok {
            return Err(Error::InvalidUnitName {
                service: name.into(),
                unit: unit.clone(),
            });
        }
        // An instance is also shadowed by a host-owned template.
        let template = template_of(unit);
        for candidate in std::iter::once(unit.as_str()).chain(template.as_deref()) {
            if let Some(dir) = host_dirs.iter().find(|d| d.join(candidate).exists()) {
                return Err(Error::HostUnitConflict {
                    service: name.into(),
                    unit: unit.clone(),
                    path: dir.join(candidate),
                });
            }
        }
    }
    Ok(())
}

fn read_units(name: &str, artifact: &Path) -> Result<Units> {
    let mut units = Units::new();
    let units_dir = artifact.join("units");
    let context = || format!("read {}", units_dir.display());
    for entry in fs::read_dir(&units_dir).map_err(Error::io(context()))? {
        let entry = entry.map_err(Error::io(context()))?;
        let target = fs::canonicalize(entry.path()).map_err(Error::io(context()))?;
        units.insert(entry.file_name().to_string_lossy().into_owned(), target);
    }
    let host_dirs: Vec<PathBuf> = HOST_UNIT_DIRS.iter().map(PathBuf::from).collect();
    validate_units(name, &units, &host_dirs)?;
    // Generators travel with the units so switch and remove handle them.
    let gen_dir = artifact.join("generators");
    for entry in fs::read_dir(&gen_dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !file.starts_with(&format!("{name}-")) || file.contains('.') {
            return Err(Error::InvalidUnitName {
                service: name.into(),
                unit: file,
            });
        }
        let target = fs::canonicalize(entry.path())
            .map_err(Error::io(format!("read {}", gen_dir.display())))?;
        units.insert(file, target);
    }
    read_dropins(name, artifact, Path::new(RUN_DIR), &mut units)?;
    if units.is_empty() {
        return Err(Error::NoUnits(name.into()));
    }
    Ok(units)
}

/// Drop-ins and the profile travel with the units too, keyed by their path
/// below /run, so every switch, rollback and boot relink covers them.
fn read_dropins(name: &str, artifact: &Path, run: &Path, units: &mut Units) -> Result<()> {
    let root = artifact.join("run");
    let mut files = Vec::new();
    run_files(&root, "", &mut files);
    for key in files {
        let owned = key.rsplit_once('/').is_some_and(|(dir, file)| {
            DROPIN_DIRS.contains(&dir)
                && (file == name
                    || file.starts_with(&format!("{name}."))
                    || file.starts_with(&format!("{name}-")))
        });
        if !owned {
            return Err(Error::InvalidDropin {
                service: name.into(),
                path: key,
            });
        }
        // Flakelet only ever replaces its own links.
        let link = run.join(&key);
        if link
            .symlink_metadata()
            .is_ok_and(|m| !m.file_type().is_symlink())
        {
            return Err(Error::HostUnitConflict {
                service: name.into(),
                unit: key,
                path: link,
            });
        }
        let target = fs::canonicalize(root.join(&key))
            .map_err(Error::io(format!("read {}", root.display())))?;
        units.insert(key, target);
    }
    Ok(())
}

/// Files below `dir` as relative paths. Only real directories are
/// descended, so a profile stays one entry.
fn run_files(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            run_files(&entry.path(), &format!("{rel}/"), out);
        } else {
            out.push(rel);
        }
    }
}

/// Start the optional `<name>-health.service` probe, then check for failed
/// units. Readiness/liveness beyond that is the units' own business.
fn health_check_run(name: &str, units: &Units) -> Result<()> {
    let probe = format!("{name}-health.service");
    if units.contains_key(&probe) && !start_oneshot(&probe)? {
        return Err(Error::HealthCheckFailed {
            service: name.into(),
            unit: probe,
        });
    }
    if let Some(unit) = failed(units)?.into_iter().next() {
        return Err(Error::UnitFailed {
            service: name.into(),
            unit,
        });
    }
    Ok(())
}

fn is_dropin(unit: &str) -> bool {
    unit.contains('/')
}

fn is_generator(unit: &str) -> bool {
    !unit.contains('.')
}

/// Only unit files are known to systemd by name.
fn is_unit(unit: &str) -> bool {
    !is_dropin(unit) && !is_generator(unit)
}

fn link_path(unit: &str) -> PathBuf {
    Path::new(if is_dropin(unit) {
        RUN_DIR
    } else if is_generator(unit) {
        GENERATOR_DIR
    } else {
        RUNTIME_UNIT_DIR
    })
    .join(unit)
}

fn in_dir(unit: &str, dir: &str) -> bool {
    unit.strip_prefix(dir).is_some_and(|f| f.starts_with('/'))
}

fn has_profile(units: &Units) -> bool {
    units.keys().any(|u| in_dir(u, PROFILES))
}

/// `foo@.service` cannot be started or queried itself, only linked.
fn is_template(unit: &str) -> bool {
    unit.contains("@.")
}

/// `foo@1.service` -> `foo@.service`.
fn template_of(unit: &str) -> Option<String> {
    let (base, suffix) = unit.rsplit_once('.')?;
    let (prefix, instance) = base.split_once('@')?;
    (!instance.is_empty()).then(|| format!("{prefix}@.{suffix}"))
}

/// Replace `old` by `new`. Everything of `old` is stopped and unlinked
/// before anything of `new` starts, so ports and sockets are free.
pub fn switch(old: &Units, new: &Units) -> Result<()> {
    // Running X-RestartIfChanged=false services present in both keep
    // running, and so does their socket, which could not restart while
    // they do.
    let mut keep = Vec::new();
    for (unit, path) in new.iter().filter(|(u, _)| u.ends_with(".service")) {
        if !old.contains_key(unit) || UnitFile::read(unit, path)?.restart_if_changed {
            continue;
        }
        let names = if is_template(unit) {
            instances(unit)?
        } else {
            vec![unit.clone()]
        };
        for (service, _) in show(&names, "ActiveState")?
            .into_iter()
            .filter(|(_, s)| s != "inactive" && s != "failed")
        {
            let socket = service.replace(".service", ".socket");
            // A socket unit that lost its fd in an earlier reload only
            // recovers through a restart, which the running service blocks.
            if !socket_listening(&socket)? {
                eprintln!("flakelet: {socket} has no listener, restarting it with {service}");
                continue;
            }
            keep.push(socket);
            keep.push(service);
        }
    }
    // Drop-ins in both are replaced in place: a polkit rule or a command
    // must not vanish for a moment while the service is switched.
    keep.extend(
        old.keys()
            .filter(|u| is_dropin(u) && new.contains_key(*u))
            .cloned(),
    );
    remove_except(old, &keep)?;
    // Otherwise load() rebuilds the tree once the new profile is linked.
    if has_profile(old) && !has_profile(new) {
        refresh_profile()?;
    }
    start(new, true)
}

/// Whether every unix `ListenStream=` of `socket` has a listener. After
/// "no socket file descriptors are open. Unit not functional" systemd
/// still reports the unit as `active (listening)`.
fn socket_listening(socket: &str) -> Result<bool> {
    let listen = show(std::slice::from_ref(&socket.to_owned()), "Listen")?;
    let table = fs::read_to_string("/proc/net/unix").unwrap_or_default();
    Ok(listen
        .iter()
        .flat_map(|(_, v)| v.lines())
        .filter_map(|l| l.strip_suffix(" (Stream)"))
        .filter(|p| p.starts_with('/'))
        .all(|path| unix_listener(&table, path)))
}

fn unix_listener(table: &str, path: &str) -> bool {
    // Num RefCount Protocol Flags Type St Inode Path, St 01 = LISTEN
    table.lines().any(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        f.get(5) == Some(&"01") && f.get(7) == Some(&path)
    })
}

/// Stop all loaded units. Links stay in place.
pub fn stop(units: &Units) -> Result<()> {
    stop_except(units, &[])
}

fn stop_except(units: &Units, keep: &[String]) -> Result<()> {
    let stop: Vec<String> = loaded(units)?
        .into_iter()
        .filter(|u| !keep.contains(u))
        .collect();
    // Triggers first: in a single job systemd stops the service before its
    // socket, and a pending connection re-activates it in between.
    let (triggers, rest): (Vec<_>, Vec<_>) = stop
        .iter()
        .map(String::as_str)
        .partition(|u| u.ends_with(".socket") || u.ends_with(".timer") || u.ends_with(".path"));
    for batch in [triggers, rest] {
        if !batch.is_empty() {
            let mut args = vec!["stop"];
            args.extend(batch);
            systemctl(&args)?;
        }
    }
    Ok(())
}

/// Stop, disable and unlink all units.
pub fn remove(units: &Units) -> Result<()> {
    remove_except(units, &[])?;
    if has_profile(units) {
        refresh_profile()?;
    }
    Ok(())
}

fn remove_except(units: &Units, keep: &[String]) -> Result<()> {
    if units.is_empty() {
        return Ok(());
    }
    stop_except(units, keep)?;
    // Kept units are disabled too so WantedBy reflects the new generation.
    let loaded = loaded(units)?;
    if !loaded.is_empty() {
        let mut args = vec!["disable", "--runtime"];
        args.extend(loaded.iter().map(String::as_str));
        systemctl(&args)?;
        let _ = Command::new("systemctl")
            .arg("reset-failed")
            .args(&loaded)
            .output();
    }
    // A running socket whose unit file is missing during a daemon-reload
    // loses its listening fd for good, so kept units stay linked and are
    // relinked in place by start().
    let kept_files: Vec<String> = keep
        .iter()
        .map(|u| template_of(u).unwrap_or_else(|| u.clone()))
        .collect();
    for unit in units.keys().filter(|u| !kept_files.contains(u)) {
        match fs::remove_file(link_path(unit)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(format!("unlink unit {unit}"))(e))
            }
            _ => {}
        }
    }
    systemctl(&["daemon-reload"])
}

/// Link all units, enable and start those with an [Install] section.
/// Units without one are pulled in on demand (socket, timer).
/// At boot `block` is false so the start jobs join the running boot
/// transaction instead of deadlocking on it.
pub fn start(units: &Units, block: bool) -> Result<()> {
    if units.is_empty() {
        return Ok(());
    }
    load(units)?;
    // A failure from before this start must not fail the health check.
    let _ = Command::new("systemctl")
        .arg("reset-failed")
        .args(concrete(units)?)
        .output();

    let mut installed = Vec::new();
    let mut generated = Vec::new();
    for (unit, path) in units {
        if !is_unit(unit) || !UnitFile::read(unit, path)?.install {
            continue;
        }
        if !is_template(unit) {
            installed.push(unit.clone());
            continue;
        }
        // Instances a generator hooked into a target during the reload.
        for i in instances(unit)?
            .into_iter()
            .filter(|i| !units.contains_key(i))
        {
            if !show(std::slice::from_ref(&i), "WantedBy,RequiredBy")?.is_empty() {
                generated.push(i);
            }
        }
    }
    if !installed.is_empty() {
        let mut enable = vec!["enable", "--runtime"];
        enable.extend(installed.iter().map(String::as_str));
        systemctl(&enable)?;
    }
    installed.extend(generated);
    if installed.is_empty() {
        return Ok(());
    }
    let mut start = vec!["start"];
    if !block {
        start.push("--no-block");
    }
    start.extend(installed.iter().map(String::as_str));
    systemctl(&start).map_err(|e| match (e, failed(units)) {
        (Error::Command { program, args, .. }, Ok(f)) if !f.is_empty() => Error::Command {
            program,
            args,
            stderr: format!("failed units: {}. See journalctl -u {}", f.join(" "), f[0]),
        },
        (e, _) => e,
    })
}

/// Link the unit files and make systemd load them, without starting.
pub fn load(units: &Units) -> Result<()> {
    for (unit, path) in units {
        link(unit, path)?;
    }
    // Directories a unit expects must exist before it starts.
    let tmpfiles: Vec<String> = units
        .keys()
        .filter(|u| in_dir(u, TMPFILES))
        .map(|u| link_path(u).display().to_string())
        .collect();
    if !tmpfiles.is_empty() {
        let mut args = vec!["--create"];
        args.extend(tmpfiles.iter().map(String::as_str));
        run("systemd-tmpfiles", &args)?;
    }
    if has_profile(units) {
        refresh_profile()?;
    }
    systemctl(&["daemon-reload"])
}

/// Rebuild the tree on PATH from the profiles of all linked services.
fn refresh_profile() -> Result<()> {
    let context = || format!("rebuild {PROFILE}");
    let profile = Path::new(PROFILE);
    let dir = profile.parent().expect("the profile has a parent");
    // Services update concurrently, the tree covers all of them.
    let _lock = crate::lock::acquire(&dir.join("sw.lock"), true, true, "profile")?;
    // Two slots: build the idle one, then swap the link atomically.
    let old = fs::read_link(profile).ok();
    let slot = if old.as_deref() == Some(Path::new(".sw-0")) {
        ".sw-1"
    } else {
        ".sw-0"
    };
    let next = dir.join(slot);
    let _ = fs::remove_dir_all(&next);
    merge_profiles(&Path::new(RUN_DIR).join(PROFILES), &next).map_err(Error::io(context()))?;
    let tmp = dir.join(".sw.tmp");
    let _ = fs::remove_file(&tmp);
    symlink(slot, &tmp).map_err(Error::io(context()))?;
    fs::rename(&tmp, profile).map_err(Error::io(context()))?;
    if let Some(old) = old {
        let _ = fs::remove_dir_all(dir.join(old));
    }
    Ok(())
}

/// One tree of symlinks over all profiles, so a single PATH entry also
/// covers services installed later. On a clash the first service by name
/// wins, like packages in NixOS' system path.
fn merge_profiles(profiles: &Path, out: &Path) -> std::io::Result<()> {
    fs::create_dir_all(out)?;
    let mut names: Vec<_> = fs::read_dir(profiles)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        // A link that is being replaced right now.
        .filter(|n| !n.to_string_lossy().starts_with('.'))
        .collect();
    names.sort();
    for name in names {
        // A broken profile must not block the other services.
        if let Err(e) = merge_tree(&profiles.join(&name), out) {
            eprintln!("flakelet: profile of {}: {e}", name.to_string_lossy());
        }
    }
    Ok(())
}

fn merge_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        // Dangling links are skipped.
        let Ok(src) = fs::canonicalize(entry.path()) else {
            continue;
        };
        let dst = to.join(entry.file_name());
        // Directories of the tree are real, files are links.
        let taken = dst.symlink_metadata().ok().map(|m| m.is_dir());
        match (src.is_dir(), taken) {
            (true, None) => {
                fs::create_dir(&dst)?;
                merge_tree(&src, &dst)?;
            }
            (true, Some(true)) => merge_tree(&src, &dst)?,
            (false, None) => symlink(&src, &dst)?,
            _ => eprintln!(
                "flakelet: {} is already provided, ignoring {}",
                dst.display(),
                src.display()
            ),
        }
    }
    Ok(())
}

/// Unit names systemd can be asked about: templates replaced by the
/// instances it currently knows.
fn concrete(units: &Units) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for unit in units.keys() {
        if !is_unit(unit) {
            continue;
        }
        if is_template(unit) {
            for i in instances(unit)? {
                if !units.contains_key(&i) {
                    out.push(i);
                }
            }
        } else {
            out.push(unit.clone());
        }
    }
    Ok(out)
}

fn loaded(units: &Units) -> Result<Vec<String>> {
    Ok(show(&concrete(units)?, "LoadState")?
        .into_iter()
        .filter(|(_, s)| s != "not-found")
        .map(|(u, _)| u)
        .collect())
}

struct UnitFile {
    install: bool,
    restart_if_changed: bool,
}

impl UnitFile {
    fn read(unit: &str, path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(Error::io(format!("read unit {unit}")))?;
        Ok(Self {
            install: text.contains("[Install]"),
            restart_if_changed: !text.lines().any(|l| l.trim() == "X-RestartIfChanged=false"),
        })
    }
}

/// Instances of a template systemd currently has loaded.
fn instances(template: &str) -> Result<Vec<String>> {
    let pattern = template.replacen("@.", "@*.", 1);
    let out = Command::new("systemctl")
        .args(["list-units", "--all", "--plain", "--no-legend", &pattern])
        .output()
        .map_err(|source| Error::Spawn {
            program: "systemctl".into(),
            source,
        })?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect())
}

/// Start a oneshot probe unit; Ok(false) when the start job failed.
pub fn start_oneshot(unit: &str) -> Result<bool> {
    let status = Command::new("systemctl")
        .args(["start", unit])
        .status()
        .map_err(|source| Error::Spawn {
            program: "systemctl".into(),
            source,
        })?;
    Ok(status.success())
}

/// State of every concrete unit of the service, template instances included.
pub fn states(units: &Units) -> Result<Vec<UnitState>> {
    let names = concrete(units)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    // One D-Bus call; `systemctl show` does one round-trip per unit.
    let out = Command::new("systemctl")
        .args(["list-units", "--all", "--plain", "--no-legend"])
        .args(&names)
        .output()
        .map_err(|source| Error::Spawn {
            program: "systemctl".into(),
            source,
        })?;
    let text = String::from_utf8_lossy(&out.stdout);
    let listed: std::collections::HashMap<&str, (&str, &str)> = text
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let unit = f.next()?;
            let _load = f.next()?;
            Some((unit, (f.next()?, f.next()?)))
        })
        .collect();
    Ok(names
        .into_iter()
        .map(|unit| {
            let (active, sub) = listed
                .get(unit.as_str())
                .copied()
                .unwrap_or(("inactive", "dead"));
            UnitState {
                active: active.to_owned(),
                sub: sub.to_owned(),
                unit,
            }
        })
        .collect())
}

/// Units of the service that are in failed state.
pub fn failed(units: &Units) -> Result<Vec<String>> {
    Ok(states(units)?
        .into_iter()
        .filter(|s| s.active == "failed")
        .map(|s| s.unit)
        .collect())
}

fn show(units: &[String], property: &str) -> Result<Vec<(String, String)>> {
    if units.is_empty() {
        return Ok(Vec::new());
    }
    let out = Command::new("systemctl")
        .args(["show", "--value", "--property", property])
        .args(units)
        .output()
        .map_err(|source| Error::Spawn {
            program: "systemctl".into(),
            source,
        })?;
    // One value per unit in argument order, separated by blank lines.
    let text = String::from_utf8_lossy(&out.stdout);
    let states = text.lines().filter(|l| !l.is_empty());
    Ok(units
        .iter()
        .zip(states)
        .map(|(u, s)| (u.clone(), s.to_string()))
        .collect())
}

fn link(unit: &str, target: &PathBuf) -> Result<()> {
    let context = || format!("link unit {unit}");
    let path = link_path(unit);
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{file}.tmp"));
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(Error::io(context()))?;
    }
    let _ = fs::remove_file(&tmp);
    symlink(target, &tmp).map_err(Error::io(context()))?;
    fs::rename(&tmp, &path).map_err(Error::io(context()))
}

fn systemctl(args: &[&str]) -> Result<()> {
    run("systemctl", args)
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|source| Error::Spawn {
            program: program.into(),
            source,
        })?;
    if !out.status.success() {
        return Err(Error::Command {
            program: program.into(),
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::slice;

    #[test]
    fn unit_names_are_validated() {
        let tmp = tempfile::tempdir().unwrap();
        let host_dir = tmp.path().to_path_buf();
        let units = |names: &[&str]| -> Units {
            names
                .iter()
                .map(|n| (n.to_string(), "/nix/store/x".into()))
                .collect()
        };

        let ok = units(&[
            "web.service",
            "web.socket",
            "web-worker.timer",
            "web-pre.target",
            "web@.service",
            "web-agent@.socket",
            "web-agent@1.socket",
        ]);
        assert!(validate_units("web", &ok, slice::from_ref(&host_dir)).is_ok());

        for bad in [
            "webfoo.service",
            "other.service",
            "web.mount",
            "web",
            "web-x.swap",
            "web-a@b@c.service",
            "webx@.service",
        ] {
            assert!(
                matches!(
                    validate_units("web", &units(&[bad]), &[]),
                    Err(Error::InvalidUnitName { .. })
                ),
                "{bad} should be rejected"
            );
        }

        // A unit the host already owns must not be shadowed.
        fs::write(host_dir.join("web.service"), "").unwrap();
        assert!(matches!(
            validate_units("web", &units(&["web.service"]), slice::from_ref(&host_dir)),
            Err(Error::HostUnitConflict { .. })
        ));
        // An instance would be backed by a host template.
        fs::write(host_dir.join("web-agent@.socket"), "").unwrap();
        assert!(matches!(
            validate_units("web", &units(&["web-agent@1.socket"]), &[host_dir]),
            Err(Error::HostUnitConflict { .. })
        ));
    }

    #[test]
    fn artifact_keeps_templates_instances_and_generators() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let template = root.join("units/flakelet-test@.service");
        fs::create_dir(root.join("units")).unwrap();
        fs::write(&template, "").unwrap();
        symlink(&template, root.join("units/flakelet-test@1.service")).unwrap();
        let generator = root.join("generators/flakelet-test-extra");
        fs::create_dir(root.join("generators")).unwrap();
        fs::write(&generator, "").unwrap();

        let units = Systemd.read_units("flakelet-test", root).unwrap();
        assert_eq!(units["flakelet-test@.service"], template);
        assert_eq!(units["flakelet-test@1.service"], template);
        assert_eq!(units["flakelet-test-extra"], generator);
        fs::write(root.join("generators/foreign"), "").unwrap();
        assert!(matches!(
            Systemd.read_units("flakelet-test", root),
            Err(Error::InvalidUnitName { .. })
        ));
    }

    #[test]
    fn artifact_dropins_are_keyed_by_their_path_below_run() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = fs::canonicalize(tmp.path()).unwrap();
        let (root, run) = (tmp.join("artifact"), tmp.join("run"));
        let file = root.join("run/tmpfiles.d/flakelet-test.conf");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "").unwrap();
        let env = tmp.join("env");
        fs::create_dir_all(env.join("bin")).unwrap();
        fs::create_dir_all(root.join("run/flakelet/profiles")).unwrap();
        symlink(&env, root.join("run/flakelet/profiles/flakelet-test")).unwrap();

        let mut units = Units::new();
        read_dropins("flakelet-test", &root, &run, &mut units).unwrap();
        assert_eq!(units["tmpfiles.d/flakelet-test.conf"], file);
        // The profile is one entry, not its files.
        assert_eq!(units["flakelet/profiles/flakelet-test"], env);
        assert_eq!(units.len(), 2);
        assert!(units.keys().all(|u| !is_unit(u)) && has_profile(&units));
        assert_eq!(
            link_path("tmpfiles.d/flakelet-test.conf"),
            Path::new("/run/tmpfiles.d/flakelet-test.conf")
        );

        // A service may consist of drop-ins alone, but not of nothing.
        fs::create_dir(root.join("units")).unwrap();
        assert_eq!(Systemd.read_units("flakelet-test", &root).unwrap(), units);
        fs::remove_dir_all(root.join("run")).unwrap();
        assert!(matches!(
            Systemd.read_units("flakelet-test", &root),
            Err(Error::NoUnits(_))
        ));

        // A file the host put there is never replaced.
        fs::create_dir_all(run.join("tmpfiles.d")).unwrap();
        fs::write(run.join("tmpfiles.d/web.conf"), "").unwrap();
        // Neither is another service's name or an unknown directory accepted.
        for (bad, conflict) in [
            ("tmpfiles.d/web.conf", true),
            ("tmpfiles.d/other.conf", false),
            ("tmpfiles.d/webx.conf", false),
            ("sysctl.d/web.conf", false),
            ("web.conf", false),
        ] {
            let root = tmp.join(bad.replace('/', "_"));
            let file = root.join("run").join(bad);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "").unwrap();
            let result = read_dropins("web", &root, &run, &mut Units::new());
            assert!(
                match result {
                    Err(Error::HostUnitConflict { .. }) => conflict,
                    Err(Error::InvalidDropin { .. }) => !conflict,
                    _ => false,
                },
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn profiles_merge_into_one_tree_and_the_first_service_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = fs::canonicalize(tmp.path()).unwrap();
        let profiles = tmp.join("profiles");
        let file = |path: &str| {
            let path = tmp.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            path
        };
        let tool = file("a/bin/tool");
        let lib = file("a/lib");
        file("b/bin/tool");
        let other = file("b/bin/other");
        file("b/lib/x");
        file("b/share/man/man1/other.1");
        file("c/share/man/man1/third.1");
        file("d/bin/hidden");
        fs::create_dir(&profiles).unwrap();
        for name in ["a", "b", "c"] {
            symlink(tmp.join(name), profiles.join(name)).unwrap();
        }
        // Neither a broken profile nor a link in mid-replacement gets in the way.
        symlink("/nonexistent", profiles.join("broken")).unwrap();
        symlink(tmp.join("d"), profiles.join(".d.tmp")).unwrap();

        let out = tmp.join("out");
        merge_profiles(&profiles, &out).unwrap();
        assert_eq!(fs::read_link(out.join("bin/tool")).unwrap(), tool);
        assert_eq!(fs::read_link(out.join("bin/other")).unwrap(), other);
        // A file is not replaced by a later service's directory.
        assert_eq!(fs::read_link(out.join("lib")).unwrap(), lib);
        // Directories of several services merge.
        assert!(out.join("share/man/man1/other.1").exists());
        assert!(out.join("share/man/man1/third.1").exists());
        assert!(!out.join("bin/hidden").exists());
    }

    #[test]
    fn template_names() {
        assert!(is_template("web-agent@.socket"));
        assert!(!is_template("web-agent@1.socket"));
        assert_eq!(
            template_of("web-agent@1.socket").as_deref(),
            Some("web-agent@.socket")
        );
        assert_eq!(template_of("web-agent@.socket"), None);
        assert_eq!(template_of("web.service"), None);
    }

    #[test]
    fn proc_net_unix() {
        let t = "Num       RefCount Protocol Flags    Type St Inode Path\n\
                 00000000aa98e8a8: 00000002 00000000 00010000 0001 01 22814119 /run/a/63.sock\n\
                 00000000bb98e8a8: 00000003 00000000 00000000 0001 03 22814120 /run/a/64.sock\n";
        assert!(unix_listener(t, "/run/a/63.sock"));
        assert!(!unix_listener(t, "/run/a/64.sock"));
        assert!(!unix_listener(t, "/run/a/65.sock"));
    }
}
