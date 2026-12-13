"""Reboot gate for a fresh, disposable Virtualization.framework macOS guest.

The operator controls the actual power cycle, network and login settings.
This script never issues a reboot or shutdown command.
"""
import argparse
import grp
import json
import os
from pathlib import Path
import platform
import plistlib
import pwd
import re
import subprocess
import sys
import time
import urllib.request


ROOTS = Path("/nix/var/nix/gcroots")
HOST = "org.nixos.flakelet-host"
CURRENT = Path("/run/current-system")
PROFILE = Path("/nix/var/nix/profiles/system")
WITNESS = Path("/Library/LaunchDaemons/cc.sebbe.flakelet-release-check.plist")


def run(*cmd):
    return subprocess.check_output(cmd, text=True, timeout=180).strip()


def session():
    return run("/usr/sbin/sysctl", "-n", "kern.bootsessionuuid")


def wait_for(predicate, description):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(1)
    raise TimeoutError(description)


def cli(*args):
    return run(CURRENT / "sw/bin/flakelet", *args)


def switch(system):
    print("Activating", system, flush=True)
    # Match darwin-rebuild switch. The RunAtLoad activate-system job reads
    # this profile during activation and can otherwise restore stale /etc.
    run("nix-env", "-p", PROFILE, "--set", system.resolve())
    subprocess.run([system / "activate"], check=True, timeout=240)
    assert CURRENT.resolve() == system.resolve()
    assert Path("/etc/static").resolve() == (system / "etc").resolve()


def witness_job(name, marker):
    log = "/var/log/" + name + ".log"
    return {
        "Label": WITNESS.stem,
        "RunAtLoad": True,
        "ProgramArguments": [
            "/bin/sh", "-ec",
            'echo "Waiting for Nix"; /bin/wait4path /nix/store; echo "Checking recovery"; exec "$@"',
            "verify", str(marker / "python/bin/python3"), "-I", "-u",
            str(marker / "verify.py"), "--disposable-vm", name,
        ],
        "EnvironmentVariables": {
            "PATH": "/nix/var/nix/profiles/default/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": "/var/root",
        },
        "StandardOutPath": log,
        "StandardErrorPath": log,
    }


def install_witness(name, marker):
    """Observe boot in the system domain, independent of login and SSH."""
    (marker / "verify.py").write_bytes(Path(__file__).read_bytes())
    job = witness_job(name, marker)
    with WITNESS.open("xb") as file:
        plistlib.dump(job, file)
    WITNESS.chmod(0o644)
    print("Inspect", job["StandardOutPath"], "after the offline boot")


def loaded(label):
    result = subprocess.run(["/bin/launchctl", "print", "system/" + label],
                            text=True, capture_output=True, timeout=15)
    if result.returncode == 113:
        return False
    result.check_returncode()
    return True


def check(name, version, generation):
    def ready():
        states = json.loads(cli("status", "--json"))
        return (len(states) == 1 and states[0]["name"] == name
                and states[0]["generation"] == generation
                and not states[0]["updating"] and not states[0]["failed_units"])

    wait_for(ready, f"{name} generation {generation} failed to become ready")
    [status] = json.loads(cli("status", "--json"))
    assert not status["last_error"] and not status["held"], status
    assert len(status["unit_states"]) == 1
    assert status["unit_states"][0]["active"] == "active"
    label = "cc.sebbe.flakelet." + name
    assert loaded(label) and loaded(HOST)
    assert not (Path("/Library/LaunchDaemons") / (label + ".plist")).exists()
    pid = re.search(r"\tpid = (\d+)", run("/bin/launchctl", "print", "system/" + label)).group(1)
    listeners = run("/usr/sbin/lsof", "-nP", "-t", "-iTCP:18273", "-sTCP:LISTEN").splitlines()
    assert listeners == [pid], listeners
    with urllib.request.urlopen("http://127.0.0.1:18273/", timeout=5) as response:
        assert response.read().decode() == version
    config = json.loads(Path("/etc/flakelet/config.json").read_text())
    export = Path(config["runtime_dir"]) / "exports" / (name + ".json")
    assert json.loads(export.read_text()) == {"version": version}
    print(f"{name} generation {generation} served {version} with matching export, PID {pid}")


def stage(name, systems, marker):
    if CURRENT.exists() or PROFILE.exists() or marker.exists() or WITNESS.exists() or loaded(HOST):
        raise SystemExit("Use a fresh guest without an existing nix-darwin installation")
    if (any(u.pw_uid == 847 or u.pw_name == "_flakelet" for u in pwd.getpwall())
            or any(g.gr_gid == 847 or g.gr_name == "_flakelet" for g in grp.getgrall())):
        raise SystemExit("The test evaluator account or ID already exists")
    if loaded("cc.sebbe.flakelet." + name):
        raise SystemExit("Service label already in use")
    versions = ["one", "two", "three"]
    paths = {v: (systems / v).resolve(strict=True) for v in [*versions, "withdraw", "off", "python"]}
    for v in versions:
        cfg = json.loads((paths[v] / "etc/flakelet/config.json").read_text())
        assert list(cfg["services"]) == [name]
    marker.mkdir(mode=0o700)
    for key in ["three", "withdraw", "off", "python"]:
        (marker / key).symlink_to(paths[key])
    (marker / "session").write_text(session())
    for generation, version in enumerate(versions, 1):
        switch(paths[version])
        check(name, version, generation)

    roots = ROOTS / "flakelet" / name
    old = json.loads((roots / "gen-1/manifest.json").read_text())["artifact"]
    cli("gc", "--keep", "2")
    assert sorted(p.name for p in roots.glob("gen-*")) == ["gen-2", "gen-3"]
    # This gate runs only in a disposable VM. Keep the two rollback
    # generations reachable through Flakelet's own roots, not a fixture link.
    run("nix-env", "-p", PROFILE, "--delete-generations", "old")
    subprocess.run(["nix-store", "--gc"], check=True, timeout=300)
    assert not Path(old).exists(), "an external root still retains the oldest artifact"
    cli("rollback", name)
    check(name, "two", 2)
    install_witness(name, marker)
    print("Ready for an offline restart without user login")


def offline():
    assert Path("/dev/console").stat().st_uid == 0, "a console user is logged in"
    assert not run("/usr/bin/who"), "a user session is open"
    for family in ["inet", "inet6"]:
        routes = run("/usr/sbin/netstat", "-rn", "-f", family)
        assert not re.search(r"^default\s", routes, re.M), "guest has a default route"
    print("No login or default route, console owned by root")


def verify(name, marker):
    before = (marker / "session").read_text()
    now = session()
    assert now and before != now, "the guest has not restarted"
    offline()
    # wait4path observes mounts. The profile is a symlink created later
    # by nix-darwin, so check the CLI path directly with a deadline.
    wait_for(lambda: (CURRENT / "sw/bin/flakelet").is_file(), "nix-darwin profile")
    stamp = Path("/var/lib/flakelet/host.json")
    wait_for(lambda: stamp.is_file() and json.loads(stamp.read_text())["session"] == now, "boot restore")
    check(name, "two", 2)
    offline()
    print(f"Offline boot verified before login ({before} -> {now})")
    switch(marker / "withdraw")
    wait_for(lambda: not loaded("cc.sebbe.flakelet." + name), "withdrawal")
    wait_for(lambda: not (ROOTS / "flakelet" / name).exists(), "root cleanup")
    assert not (Path("/var/lib/flakelet") / name).exists()
    assert not (Path("/var/lib/flakelet-runtime/exports") / (name + ".json")).exists()
    switch(marker / "off")
    assert not loaded(HOST)
    assert not Path("/Library/LaunchDaemons/org.nixos.flakelet-host.plist").exists()
    assert not os.path.lexists("/etc/flakelet/config.json")
    assert not any(u.pw_name == "_flakelet" for u in pwd.getpwall())
    assert not any(g.gr_name == "_flakelet" for g in grp.getgrall())
    WITNESS.unlink()
    for key in ["three", "withdraw", "off", "python", "session", "verify.py"]:
        (marker / key).unlink()
    marker.rmdir()
    print("PASS: verified withdrawal, job removal, evaluator retirement and GC root cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-vm", action="store_true", required=True)
    parser.add_argument("name")
    parser.add_argument("systems", nargs="?", type=Path, help="stage these systems, or omit to verify after restart")
    args = parser.parse_args()
    if (platform.system() != "Darwin" or platform.machine() != "arm64" or os.getuid() != 0
            or not run("/usr/sbin/sysctl", "-n", "hw.model").startswith("VirtualMac")
            or not re.fullmatch(r"release[a-f0-9]{12}", args.name) or not __debug__):
        sys.exit("Requires root in a disposable arm64 macOS VM, assertions enabled and a unique release name")
    marker = ROOTS / args.name
    if args.systems:
        stage(args.name, args.systems, marker)
    else:
        verify(args.name, marker)
