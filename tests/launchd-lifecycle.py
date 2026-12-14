"""Opt-in native test. Run as a regular user on an Apple silicon test Mac with sudo."""
import json
import os
from pathlib import Path
import platform
import re
import secrets
import socket
import subprocess
import tempfile
import time
import urllib.request


def run(*cmd, ok=True, timeout=100):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if (p.returncode == 0) != ok:
        raise RuntimeError(f"{cmd} exited {p.returncode}\n{p.stdout}\n{p.stderr}")
    return p.stdout.strip() if ok else p.stdout + p.stderr


def root(*cmd, **kwargs):
    return run("/usr/bin/sudo", "-n", *cmd, **kwargs)


def show():
    return root("/bin/launchctl", "print", domain)


def gone():
    err = root("/bin/launchctl", "print", domain, ok=False)
    assert "Could not find service" in err, err


def request():
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=2) as response:
        return response.read().decode()


def exercise(fixtures):
    cli = [binary, "--config", str(fixtures / "config")]

    def command(*args, **kwargs):
        return root(*cli, *args, **kwargs)

    def activate(version, ok=True):
        return command("activate", name, str(fixtures / version), ok=ok)

    def check(version, generation, held=False):
        [status] = json.loads(command("status", "--json"))
        assert status["generation"] == generation and bool(status["held"]) == held, status
        assert status["unit_states"][0]["active"] == "active", status
        assert request() == version
        assert json.loads(root("/bin/cat", export))["version"] == version

    export = str(directory / "run/exports" / f"{name}.json")
    assert "invalid artifact" in activate("invalid", ok=False)
    gone()
    foreign = str(directory / "other.plist")
    root("/usr/bin/install", "-m", "644", str(fixtures / "foreign"), foreign)
    root("/bin/launchctl", "bootstrap", "system", foreign)
    try:
        assert "foreign job" in activate("one", ok=False)
        assert f"path = {foreign}" in show()
    finally:
        root("/bin/launchctl", "bootout", "system", foreign)
    print("Rejected a wrong platform and preserved a foreign job")

    assert "rolled back" in activate("crash", ok=False)
    gone()
    assert not Path(export).exists()
    [failed] = json.loads(command("status", "--json"))
    assert failed["generation"] is None and failed["held"], failed
    print("A failed first install left no job, exports or active generation")
    activate("one")
    check("one", 1)
    activate("two")
    check("two", 2)
    print("Two healthy versions, including delayed readiness under _www")
    assert "invalid artifact" in activate("invalid", ok=False)
    check("two", 2)
    for version, expected in [("crash", "did not stay running"), ("timeout", "timed out")]:
        failure = activate(version, ok=False)
        assert expected in failure and "rolled back" in failure, failure
        check("two", 2, held=True)
        assert "held after previous failure" in command("update", name, ok=False)
        assert not (directory / "roots" / name / "gen-3").exists()
        print(f"Restored service and exports after {version}, held failed candidate")

    command("rollback", name)
    check("one", 1, held=True)
    command("disable", name)
    gone()
    command("enable", name)
    check("one", 1, held=True)
    print("Manual rollback and disable/enable passed")

    # Interrupt the process only after it has replaced the job, while the
    # delayed probe is in flight. Never signal a PID based on a stale lock.
    args = [*cli, "activate", name, str(fixtures / "two")]
    with subprocess.Popen(["/usr/bin/sudo", "-n", *args]) as update:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and update.poll() is None:
            info = subprocess.run(["/usr/bin/sudo", "-n", "/bin/launchctl", "print", domain],
                                  text=True, capture_output=True, timeout=5).stdout
            if server_path(fixtures / "two") in info and "state = running" in info:
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("missed interrupted switch window")
        lock = root("/bin/cat", str(directory / "state" / name / "lock"))
        pid = re.fullmatch(r"pid (\d+) update", lock).group(1)
        process = root("/bin/ps", "-ww", "-p", pid, "-o", "command=")
        assert name in process and "activate" in process and "flakelet" in process
        root("/bin/kill", "-KILL", pid)
        assert update.wait(timeout=10) != 0
    command("boot")
    check("one", 1, held=True)
    print("Interrupted activation recovered the committed job")
    command("remove", name)
    gone()
    activate("one")
    check("one", 1)
    original_pid = re.search(r"\tpid = (\d+)", show()).group(1)
    published = Path(export).stat()
    activate("metadata")
    check("one", 2)
    manifest = json.loads(root("/bin/cat", str(directory / "roots" / name / "gen-2/manifest.json")))
    assert manifest["flake_rev"] == "docs-only"
    assert re.search(r"\tpid = (\d+)", show()).group(1) == original_pid
    assert Path(export).stat().st_ino == published.st_ino
    # A different probe on the exact same plist must still gate activation.
    assert "health probe failed" in activate("changedProbe", ok=False)
    check("one", 2, held=True)
    print("Metadata preserved PID and exports, changed probe triggered rollback")
    command("remove", name)
    gone()
    assert not Path(export).exists()
    assert not (directory / "state" / name).exists()
    assert not (directory / "roots" / name).exists()
    print("Removed the job, exports, state and generation roots")


def server_path(artifact):
    import plistlib
    job = plistlib.loads(next((artifact / "units").iterdir()).read_bytes())
    return job["ProgramArguments"][-1]


if __name__ == "__main__":
    if (platform.system(), platform.machine()) != ("Darwin", "arm64") or os.getuid() == 0:
        raise SystemExit("Run as a regular user on an Apple silicon Mac")
    name = "test" + secrets.token_hex(8)
    domain = f"system/cc.sebbe.flakelet.{name}"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    with tempfile.TemporaryDirectory() as tmp:
        binary = run("nix", "build", "--print-out-paths", "--out-link", tmp + "/bin",
                     ".#flakelet", timeout=600) + "/bin/flakelet"
        gone()
        directory = Path("/private/var/lib") / f"flakelet-{name}"
        root("/bin/mkdir", "-m", "755", str(directory))
        try:
            expr = f'''import ./tests/launchd-fixtures.nix {{
              flake = builtins.getFlake (toString ./.);
              name = "{name}"; port = {port}; dir = "{directory}";
            }}'''
            fixtures = run("nix", "build", "--print-out-paths", "--out-link", tmp + "/fixtures",
                           "--impure", "--expr", expr, timeout=600)
            exercise(Path(fixtures))
        finally:
            # Only unload the two exact plist paths created by this invocation.
            for path in [directory / "other.plist", directory / "run/launchd" / (domain.split("/")[1] + ".plist")]:
                if path.exists():
                    subprocess.run(["/usr/bin/sudo", "-n", "/bin/launchctl", "bootout", "system", path],
                                   stderr=subprocess.DEVNULL, timeout=15)
            gone()
            root("/bin/rm", "-rf", str(directory))
