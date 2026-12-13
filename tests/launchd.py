"""Check the Darwin artifacts, including the executable store references."""

import hashlib
import json
import os
import plistlib
import sys
from pathlib import Path


def load_job(artifact):
    label = "cc.sebbe.flakelet.web"
    [path] = (artifact / "units").iterdir()
    assert path.name == f"{label}.plist"
    job = plistlib.loads(path.read_bytes())
    assert job["Label"] == label
    return job


prebuilt, runtime, simple = map(Path, sys.argv[1:])
for artifact in [prebuilt, runtime]:
    meta = json.loads((artifact / "meta.json").read_text())
    assert meta["version"] == 1
    assert meta["system"] == "aarch64-darwin"
    assert meta["name"] == "web"
    if artifact == prebuilt:
        assert meta["flake_url"] == "prebuilt:web"
        assert meta["flake_rev"] == ""
        assert meta["settings_hash"] == hashlib.sha256(b'{"port":9000}').hexdigest()
    else:
        assert meta["flake_url"] == "github:example/web/rev"
        assert meta["flake_rev"] == "rev"
        assert meta["settings_hash"] == "driver-hash"

    job = load_job(artifact)
    assert job["UserName"] == "nobody"
    assert job["RunAtLoad"] is True and job["KeepAlive"] is True
    program, *args, root = job["ProgramArguments"]
    assert args == ["-m", "http.server", "9000", "--bind", "127.0.0.1", "--directory"]
    assert os.access(program, os.X_OK)
    assert (Path(root) / "index.html").read_text() == "ready"

    health = json.loads((artifact / "health.json").read_text())
    [probe] = health["argv"]
    assert health["timeout_seconds"] == 60
    assert os.access(probe, os.X_OK)
    assert json.loads((artifact / "exports.json").read_text())["ports"]["http"]["port"] == 9000
    assert json.loads((artifact / "state.json").read_text()) == {
        "folders": [], "dump": None, "restore": None
    }

escaped = load_job(simple)
assert escaped["UserName"] == "_web" and escaped["GroupName"] == "staff"
assert escaped["ProgramArguments"] == ["/bin/echo", "a & b <c>"]
assert escaped["EnvironmentVariables"] == {"MESSAGE": "\"quoted\" & 'literal' <value>"}
assert escaped["StandardOutPath"] == "/var/log/web.log"
