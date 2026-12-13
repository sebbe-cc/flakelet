{
  self,
  pkgs,
  nix-darwin,
}:
let
  inherit (pkgs) lib;
  machine =
    overrides:
    (nix-darwin.lib.darwinSystem {
      modules = [
        self.darwinModules.default
        {
          system.stateVersion = 6;
          networking.hostName = "test-mac";
          nixpkgs.hostPlatform = "aarch64-darwin";
          # Also exercise a host that manages its Nix daemon separately.
          nix.enable = false;
          services.flakelets = lib.recursiveUpdate {
            enable = true;
            services.web = {
              flake = "path:${self}/templates/launchd";
              settings.port = 9101;
              autoUpdate = {
                enable = true;
                interval = "minutely";
              };
            };
            services.daily = {
              flake = "path:${self}/templates/launchd";
              settings.port = 9102;
              autoUpdate.enable = true;
            };
          } overrides;
        }
      ];
    }).config;
  host = machine { };
  settings = host.services.flakelets;
  plist = host.environment.launchDaemons."org.nixos.flakelet-host.plist".source;
  changed = (machine { services.web.settings.port = 9103; }).services.flakelets;
  credential =
    (machine { credentials.accessTokensFile = "/run/agenix/flakelet-tokens"; }).services.flakelets;
  schedules = settings.platformConfig.darwin.services;
  after = changed.platformConfig.darwin.services;
  valid = overrides: lib.all (a: a.assertion) (machine overrides).assertions;
  rejects =
    autoUpdate:
    !(builtins.tryEval
      (machine { services.web = { inherit autoUpdate; }; }).services.flakelets.configFile.drvPath
    ).success;
in
assert valid { };
assert host.users.users._flakelet.uid == settings.darwin.uid;
assert host.users.groups._flakelet.gid == settings.darwin.gid;
assert host.users.users._flakelet.isHidden;
assert host.environment.etc."flakelet/config.json".source == settings.configFile;
assert after.web.fingerprint != schedules.web.fingerprint;
assert after.daily == schedules.daily;
assert rejects { interval = "*:0/15"; };
assert rejects { randomizedDelay = "20s"; };
assert rejects { randomizedDelay = "1day"; };
assert !(valid { credentials.netrcFile = "not-a-path"; });
assert !(valid { credentials.sshKeyFile = "/nix/store/fake-key"; });
assert
  !(builtins.tryEval
    (machine { credentials.accessTokensFile = "inline-secret"; }).services.flakelets.configFile.drvPath
  ).success;
pkgs.runCommand "flakelet-darwin-host"
  {
    inherit plist;
    configFile = settings.configFile;
    changedConfig = changed.configFile;
    withCredentials = credential.configFile;
    cli = lib.getExe settings.package;
    nativeBuildInputs = [ pkgs.python3 ];
  }
  ''
    python3 - <<'PY'
    import json, os, plistlib
    from pathlib import Path
    job = plistlib.loads(Path(os.environ["plist"]).read_bytes())
    assert job["RunAtLoad"] and job["StartCalendarInterval"] == {}
    assert job["UserName"] == "root"
    assert job["EnvironmentVariables"]["PATH"] == "/usr/bin:/bin:/usr/sbin:/sbin"
    assert job["ProgramArguments"] == ["/bin/sh", "-c",
        "/bin/wait4path /nix/store && exec " + os.environ["cli"] + " --config " + os.environ["configFile"] + " host-sync"]
    cfg = json.loads(Path(os.environ["configFile"]).read_text())
    assert cfg["eval_user"] == "_flakelet" and cfg["system"] == "aarch64-darwin"
    assert cfg["darwin"]["uid"] > 0 and cfg["darwin"]["gid"] > 0
    web, daily = (cfg["darwin"]["services"][key] for key in ["web", "daily"])
    assert (web["period_minutes"], web["offset_minutes"]) == (1, 0)
    assert daily["period_minutes"] == 1440 and 0 <= daily["offset_minutes"] < 60
    credentials = json.loads(Path(os.environ["withCredentials"]).read_text())["credentials"]
    assert credentials["access_tokens_file"] == "/run/agenix/flakelet-tokens"
    PY
    mkdir "$out"
    ln -s "$configFile" "$out/config.json"
    ln -s "$changedConfig" "$out/changed.json"
    ln -s "$plist" "$out/host.plist"
    ln -s "$cli" "$out/flakelet"
  ''
