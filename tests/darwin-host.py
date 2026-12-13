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
    return p.stderr if fail else p.stdout.strip()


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
        web["settings"]["port"] = listen
        doc["services"] = {name: web}
        plan = doc["darwin"]["services"]["web"]
        doc["darwin"].update(uid=account.pw_uid, gid=account.pw_gid, services={name: plan})
        return doc

    def verify(generation, listen):
        [state] = json.loads(command("status", "--json"))
        assert state["generation"] == generation and not state["last_error"], state
        assert not state["failed_units"] and not state["held"], state
        with urllib.request.urlopen(f"http://127.0.0.1:{listen}/", timeout=3) as response:
            assert response.read() == b"ready"
        info = root(ctl, "print", "system/" + service_label)
        return re.search(r"\tpid = (\d+)", info).group(1)

    gone(host_label)
    gone(service_label)
    root("/bin/mkdir", "-m", "755", directory)
    try:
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
        root(ctl, "bootstrap", "system", host)
        try:
            deadline = time.monotonic() + 120
            while time.monotonic() < deadline:
                status = root(ctl, "print", "system/" + host_label)
                if "last exit code = 0" in status:
                    break
                if re.search(r"last exit code = [1-9]", status):
                    raise RuntimeError(root("/bin/cat", log))
                time.sleep(0.25)
            else:
                raise TimeoutError(root("/bin/cat", log))
            pid = verify(1, first)
            minute = json.loads(stamp.read_text())["applied"][name]["minute"]
            deadline = time.monotonic() + 105
            while time.monotonic() < deadline:
                latest = json.loads(stamp.read_text())["applied"][name]["minute"]
                if latest > minute:
                    break
                time.sleep(1)
            else:
                raise TimeoutError("launchd did not deliver the next calendar tick")
            assert verify(1, first) == pid
            print("Calendar tick applied once without replacing the healthy process")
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
        assert verify(1, first) == pid
        second = port()
        doc = definition("changed.json", second)
        doc["darwin"]["services"][name]["period_minutes"] = 0
        save(doc)
        command("host-sync")
        new_pid = verify(2, second)
        assert new_pid != pid
        command("host-sync")
        assert verify(2, second) == new_pid
        print("Concurrent sync excluded, unchanged job untouched, changed settings applied once")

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
        assert verify(2, second) == new_pid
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
        verify(2, second)
        command("disable", name)
        install(stamp, json.dumps(state).encode())
        command("host-sync")
        gone(service_label)
        doc["services"].clear()
        doc["darwin"]["services"].clear()
        save(doc)
        command("host-sync")
        assert json.loads(command("status", "--json")) == []
        assert not (directory / "roots" / name).exists()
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
