# Evaluate the same example as a prebuilt artifact and as the runtime driver.
{ pkgs, adios, ... }:
let
  name = "web";
  lib = import ../lib { inherit pkgs name adios; };
  build = import ../lib/artifact.nix { inherit pkgs adios; };
  module = ((import ../templates/launchd/flake.nix).outputs { }).flakelets.default;
  settings.port = 9000;
  prebuilt = build { inherit name module settings; };
  runtime = build {
    inherit name module settings;
    flakeUrl = "github:example/web/rev";
    flakeRev = "rev";
    settingsHash = "driver-hash";
  };
  job = {
    UserName = "_web";
    GroupName = "staff";
    KeepAlive = true;
    ProgramArguments = [
      "/bin/echo"
      "a & b <c>"
    ];
    EnvironmentVariables.MESSAGE = ''"quoted" & 'literal' <value>'';
    StandardOutPath = "/var/log/web.log";
  };
  simple = build {
    inherit name;
    module = _: { impl = _: { launchd = job; }; };
  };
  # Force validation on every rejected input without forcing unrelated
  # derivation attributes.
  fails = expr: !(builtins.tryEval expr).success;
  rejects = attrs: fails (lib.render attrs);
  rejectsJob = changes: rejects { launchd = job // changes; };
in
assert fails (lib.evalModule module { settings.typo = true; });
assert fails (lib.evalModule module { settings.port = "9000"; });
assert rejects { services.web.serviceConfig.ExecStart = "/bin/echo"; };
assert rejects {
  launchd = job;
  timers = { };
};
assert rejects {
  launchd = job;
  exports.state.extraFolders = [ "/var/lib/web" ];
};
assert rejects {
  launchd = job;
  exports.bad = x: x;
};
assert rejects {
  launchd = job;
  healthCheck = "relative";
};
assert rejectsJob { Label = "com.apple.example"; };
assert rejectsJob { KeepAliv = true; };
assert rejectsJob { KeepAlive = "true"; };
assert rejectsJob { KeepAlive = false; };
assert rejectsJob { ProgramArguments = [ ]; };
assert rejectsJob { ProgramArguments = [ "" ]; };
assert rejectsJob { ProgramArguments = [ "relative" ]; };
assert rejectsJob {
  ProgramArguments = [
    "/bin/echo"
    1
  ];
};
assert rejectsJob { EnvironmentVariables._module = "hidden"; };
assert rejectsJob { UserName = ""; };
assert rejects { launchd = removeAttrs job [ "UserName" ]; };
assert fails (
  (import ../lib {
    inherit pkgs adios;
    name = "../web";
  }).render
    { launchd = job; }
);
assert !(simple.entries ? "health.json");
assert !(simple.entries ? "exports.json");
assert prebuilt.entries.units.drvPath == runtime.entries.units.drvPath;
assert prebuilt.entries."health.json".drvPath == runtime.entries."health.json".drvPath;
pkgs.runCommand "flakelet-launchd-test"
  {
    inherit prebuilt runtime simple;
    nativeBuildInputs = [ pkgs.python3 ];
  }
  ''
    python3 ${./launchd.py} "$prebuilt" "$runtime" "$simple"
    mkdir -p "$out"
    ln -s "$prebuilt" "$out/prebuilt"
    ln -s "$runtime" "$out/runtime"
    ln -s "$simple/units/cc.sebbe.flakelet.web.plist" "$out/escaped.plist"
  ''
