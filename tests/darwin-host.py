"""Exercise the rendered host job on a test Mac without switching the host."""
import fcntl
import json
import os
from pathlib import Path
import platform
import plistlib
import pwd
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request


def run(*args, fail=False, timeout=120):
    p = subprocess.run(args, text=True, capture_output=True, timeout=timeout)
    if (p.returncode == 0) == fail:
        raise RuntimeError(f"{args} returned {p.returncode}\n{p.stdout}\n{p.stderr}")
    return p.stdout + p.stderr if fail else p.stdout.strip()


def root(*args, **kwargs):
    return run("/usr/bin/sudo", "-n", *args, **kwargs)


def install(path, data):
    with tempfile.NamedTemporaryFile() as tmp:
        tmp.write(data)
        tmp.flush()
        root("/usr/bin/install", "-m", "644", tmp.name, str(path))


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def check_machine(check):
    """Use a real darwinConfigurations output, independent of the installed host."""
    doc = json.loads((check / "config.json").read_text())
    source = Path(doc["flakelet_lib"]).parent
    with tempfile.TemporaryDirectory() as tmp:
        fixture = Path(tmp) / "flake.nix"
        fixture.write_text('''
        {
          inputs.flakelet.url = "path:SOURCE";
          outputs = { flakelet, ... }: {
            darwinConfigurations.test = flakelet.inputs.nix-darwin.lib.darwinSystem {
              modules = [
                flakelet.darwinModules.flakelet
                {
                  system.stateVersion = 6;
                  networking.hostName = "test-mac";
                  nixpkgs.hostPlatform = "aarch64-darwin";
                  services.flakelets = {
                    enable = true;
                    services.web.flake = "path:SOURCE/templates/launchd";
                  };
                }
              ];
            };
          };
        }
        '''.replace("SOURCE", str(source)))
        result = run(check / "flakelet", "check", "--machine", "darwin:test", "--flake",
                     "path:" + str(Path(tmp).resolve()), "web")
        assert "web: evaluated" in result, result
        print("Checked darwinConfigurations.test off-machine")


def exercise(check, name, directory):
    account = pwd.getpwnam("_www")
    cli = str((check / "flakelet").resolve())
    cfg = directory / "config.json"
    host = directory / "host.plist"
    stamp = directory / "state/host.json"
    cache = directory / "cache"
    source = directory / "source"
    export = directory / "run/exports" / f"{name}.json"
    generations = directory / "roots" / name
    host_label = "org.nixos." + name
    service_label = "cc.sebbe.flakelet." + name
    service = directory / "run/launchd" / (service_label + ".plist")
    ctl = "/bin/launchctl"

    def gone(label):
        assert "Could not find service" in root(ctl, "print", "system/" + label, fail=True)

    def command(*args, **kwargs):
        return root(cli, "--config", cfg, *args, **kwargs)

    def save(config):
        install(cfg, json.dumps(config).encode())

    def definition(filename, listen):
        # Isolate all mutable paths and use an existing unprivileged account.
        # The real host module checks its own _flakelet account separately.
        doc = json.loads((check / filename).read_text())
        doc.update(eval_user=account.pw_name, cache_dir=str(cache),
                   state_dir=str(directory / "state"), runtime_dir=str(directory / "run"),
                   gcroot_dir=str(directory / "roots"), providers_dir=str(directory / "providers"))
        web = doc["services"]["web"]
        web["flake"] = "path:" + str(source)
        web["settings"]["port"] = listen
        doc["services"] = {name: web}
        plan = doc["darwin"]["services"]["web"]
        doc["darwin"].update(uid=account.pw_uid, gid=account.pw_gid, services={name: plan})
        return doc

    def verify(generation, listen, version, held=False):
        [state] = json.loads(command("status", "--json"))
        assert state["generation"] == generation and bool(state["held"]) == held, state
        assert not state["failed_units"] and bool(state["last_error"]) == held, state
        assert len(state["unit_states"]) == 1 and state["unit_states"][0]["active"] == "active"
        exports = json.loads(export.read_text())
        assert exports["version"] == version and exports["ports"]["http"]["port"] == listen
        with urllib.request.urlopen(f"http://127.0.0.1:{listen}/", timeout=3) as response:
            assert response.read() == version.encode()
        info = root(ctl, "print", "system/" + service_label)
        return re.search(r"\tpid = (\d+)", info).group(1)

    def load_host():
        root(ctl, "bootstrap", "system", host)
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            status = root(ctl, "print", "system/" + host_label)
            if "last exit code = 0" in status:
                return
            if re.search(r"last exit code = [1-9]", status):
                raise RuntimeError(root("/bin/cat", log))
            time.sleep(0.25)
        raise TimeoutError(root("/bin/cat", log))

    gone(host_label)
    gone(service_label)
    root("/bin/mkdir", "-m", "755", directory)
    try:
        root("/bin/mkdir", "-m", "755", source)
        install(source / "flake.nix", Path(__file__).with_name("release-source.nix").read_bytes())
        install(source / "version", b"one")
        first = port()
        doc = definition("config.json", first)
        save(doc)
        job = plistlib.loads((check / "host.plist").read_bytes())
        job["Label"] = host_label
        job["ProgramArguments"][-1] = job["ProgramArguments"][-1].replace(
            str((check / "config.json").resolve()), str(cfg))
        assert str(cfg) in job["ProgramArguments"][-1]
        log = directory / "host.log"
        job.update(StandardOutPath=str(log), StandardErrorPath=str(log))
        install(host, plistlib.dumps(job))
        system = Path("/run/current-system").resolve()
        load_host()
        try:
            pid = verify(1, first, "one")
            initial = cfg.read_bytes()
            install(source / "version", b"two")
            deadline = time.monotonic() + 150
            while time.monotonic() < deadline:
                [current] = json.loads(command("status", "--json"))
                if current["generation"] == 2 and not current["updating"]:
                    break
                time.sleep(1)
            else:
                raise TimeoutError(root("/bin/cat", log))
            assert current["changed"]["by"]["unit"] == "flakelet-host"
            assert cfg.read_bytes() == initial and Path("/run/current-system").resolve() == system
            second_pid = verify(2, first, "two")
            assert pid != second_pid
            print("Calendar tick upgraded one to two without a host or configuration change")
        finally:
            root(ctl, "bootout", "system", host)
        assert cache.stat().st_uid == account.pw_uid
        # Nix creates its own cache files after dropping privileges.
        owned = root("/usr/bin/find", cache, "-user", account.pw_name, "-type", "f")
        assert owned, "missing evaluator-owned Nix cache files"
        print("RunAtLoad installed the sample through the non-root evaluator")

        # Hold the same flock from another process. A duplicate delivery must
        # exit before evaluating or switching anything.
        with (directory / "state/host.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            assert "is held" in command("host-sync", fail=True)
        # Disable the timer for deterministic, clock-independent switch checks.
        doc["darwin"]["services"][name]["period_minutes"] = 0
        save(doc)
        command("host-sync")
        assert verify(2, first, "two") == second_pid
        second = port()
        doc = definition("changed.json", second)
        doc["darwin"]["services"][name]["period_minutes"] = 0
        save(doc)
        load_host()
        try:
            new_pid = verify(3, second, "two")
            assert new_pid != second_pid
        finally:
            root(ctl, "bootout", "system", host)
        command("host-sync")
        assert verify(3, second, "two") == new_pid
        print("Concurrent sync excluded, unchanged job untouched, changed settings applied once")

        install(source / "version", b"broken")
        failure = command("update", name, fail=True)
        assert "rolled back" in failure and "health probe failed" in failure, failure
        restored = verify(3, second, "two", held=True)
        assert "held after previous failure" in command("update", name, fail=True)
        assert verify(3, second, "two", held=True) == restored
        install(source / "version", b"three")
        command("update", name, "--force")
        verify(4, second, "three")
        command("gc", "--keep", "2")
        assert sorted(p.name for p in generations.glob("gen-*")) == ["gen-3", "gen-4"]
        command("rollback", name)
        verify(3, second, "two")
        command("update", name)
        new_pid = verify(5, second, "three")
        print("Probe restored two and its exports, hold skipped retry, recovery to three and rollback after GC passed")

        # Advance only the saved schedule, then force an unsafe evaluator.
        # A due tick must fail closed even when the last version is healthy.
        schedule = doc["darwin"]["services"][name]
        schedule["period_minutes"] = 1
        state = json.loads(stamp.read_text())
        state["applied"][name]["minute"] -= 2
        install(stamp, json.dumps(state).encode())
        doc["darwin"]["uid"] = 0
        save(doc)
        assert "evaluator" in command("host-sync", fail=True)
        assert "evaluator" in command("status", "--json")
        doc["darwin"]["uid"] = account.pw_uid
        save(doc)
        root("/bin/chmod", "755", cache)
        assert "evaluator" in command("host-sync", fail=True)
        root("/bin/chmod", "700", cache)
        command("host-sync")
        assert verify(5, second, "three") == new_pid
        print("Due tick failed closed on invalid identity and recovered without a restart")

        # Simulate a new boot session with neither network nor evaluator.
        root(ctl, "bootout", "system", service)
        doc["services"][name]["flake"] = "path:/no-such-offline-flake"
        doc["darwin"]["uid"] = 0
        schedule["fingerprint"] = "changed-while-offline"
        save(doc)
        state = json.loads(stamp.read_text())
        state["session"] = "previous-boot"
        install(stamp, json.dumps(state).encode())
        command("host-sync")
        verify(5, second, "three")
        command("disable", name)
        install(stamp, json.dumps(state).encode())
        command("host-sync")
        gone(service_label)
        doc["services"].clear()
        doc["darwin"]["services"].clear()
        save(doc)
        command("host-sync")
        assert json.loads(command("status", "--json")) == []
        assert not generations.exists() and not export.exists()
        print("Offline recovery, disabled generation and withdrawal passed")
    finally:
        for path in [host, service]:
            if path.exists():
                subprocess.run(["/usr/bin/sudo", "-n", ctl, "bootout", "system", path],
                               stderr=subprocess.DEVNULL, timeout=15)
        gone(host_label)
        gone(service_label)
        root("/bin/rm", "-rf", directory)


if __name__ == "__main__":
    if (platform.system(), platform.machine()) != ("Darwin", "arm64") or os.getuid() == 0:
        raise SystemExit("Run as a regular user on an Apple silicon test Mac")
    name = "test" + secrets.token_hex(8)
    check = Path(sys.argv[1])
    check_machine(check)
    exercise(check, name, Path("/private/var/lib") / ("flakelet-" + name))
