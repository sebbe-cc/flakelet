# One system-domain LaunchDaemon per service. The host owns the account
# and Flakelet owns the label, so neither is implicitly selected by launchd.
{
  pkgs,
  name,
  t,
  check,
  jsonValue,
  script,
  fail,
}:
args:
let
  inherit (pkgs) lib;
  label = "cc.sebbe.flakelet.${name}";
  account = t.new {
    name = "account name";
    verify = v: builtins.isString v && builtins.match "[A-Za-z_][A-Za-z0-9._-]*" v != null;
  };
  absolute = t.new {
    name = "absolute path";
    verify = v: builtins.isString v && builtins.match "/[^[:cntrl:]]+" v != null;
  };
  text = t.new {
    name = "plist string";
    verify = v: builtins.isString v && builtins.match "[^[:cntrl:]]*" v != null;
  };
  jobType =
    (t.struct "launchd" {
      ProgramArguments = t.listOf text;
      UserName = account;
      GroupName = t.optionalAttr account;
      KeepAlive = t.optionalAttr t.bool;
      RunAtLoad = t.optionalAttr t.bool;
      EnvironmentVariables = t.optionalAttr (t.attrsOf text);
      WorkingDirectory = t.optionalAttr absolute;
      StandardOutPath = t.optionalAttr absolute;
      StandardErrorPath = t.optionalAttr absolute;
    }).override
      { unknown = false; };
  moduleType =
    (t.struct "Darwin service" {
      launchd = jobType;
      healthCheck = t.optionalAttr script;
      exports = t.optionalAttr (t.attrsOf jsonValue);
    }).override
      { unknown = false; };
  # shortcut: lladios' struct check dereferences an absent required member
  # when the struct also has optional ones, so presence is checked here
  # first. Drop this once the struct check reports it.
  absent = v: lib.filter (k: lib.isAttrs v && !(v ? ${k}));
  missing =
    absent args [ "launchd" ]
    ++ absent (args.launchd or null) [
      "ProgramArguments"
      "UserName"
    ];
  service =
    if missing != [ ] then
      fail "the Darwin service is missing ${lib.concatStringsSep ", " missing}"
    else
      check moduleType args;
  job = service.launchd;
  # toPlist silently omits keys named _module at any nesting depth.
  envKey = key: key != "_module" && builtins.match "[A-Za-z_][A-Za-z0-9_]*" key != null;
  plist = lib.generators.toPlist { escape = true; } (job // { Label = label; });
in
if pkgs.stdenv.hostPlatform.system != "aarch64-darwin" then
  fail "LaunchDaemon artifacts require aarch64-darwin"
else if
  builtins.stringLength name > 128 || builtins.match "[A-Za-z0-9][A-Za-z0-9_-]*" name == null
then
  fail "invalid service name for a LaunchDaemon label"
else if job.ProgramArguments == [ ] || !absolute.verify (builtins.head job.ProgramArguments) then
  fail "launchd.ProgramArguments must start with an absolute executable path"
else if !(job.RunAtLoad or false || job.KeepAlive or false) then
  fail "launchd requires RunAtLoad or KeepAlive"
else if !lib.all envKey (lib.attrNames (job.EnvironmentVariables or { })) then
  fail "invalid launchd environment variable name"
else if service ? healthCheck && !absolute.verify "${service.healthCheck}" then
  fail "healthCheck must be an absolute executable path"
else if service ? exports.state then
  fail "Darwin services do not support state transfer"
else
  {
    units."${label}.plist" = pkgs.writeText "${label}.plist" plist;
    generators = { };
    state = {
      folders = [ ];
      dump = null;
      restore = null;
    };
  }
  // lib.optionalAttrs (service ? exports) { inherit (service) exports; }
  // lib.optionalAttrs (service ? healthCheck) {
    health = {
      argv = [ "${service.healthCheck}" ];
      timeout_seconds = 60;
    };
  }
