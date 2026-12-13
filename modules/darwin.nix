{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.flakelets;
  account = "_flakelet";
  cache = "/var/lib/flakelet-cache";
  host = if config.networking.hostName == null then "localhost" else config.networking.hostName;
  periods = {
    minutely = 1;
    hourly = 60;
    daily = 1440;
  };
  delayMinutes =
    value:
    let
      parts = builtins.match "(0|[1-9][0-9]{0,4})(s|min|m|h)" value;
      amount = lib.toInt (builtins.head parts);
      unit = builtins.elemAt parts 1;
    in
    if value == "0" then
      0
    else if parts == null || (unit == "s" && lib.mod amount 60 != 0) then
      throw "flakelet: Darwin randomizedDelay must be 0 or a whole number of minutes (for example 30min or 1h)"
    else if unit == "h" then
      amount * 60
    else if unit == "s" then
      builtins.div amount 60
    else
      amount;
  schedule =
    name: svc:
    let
      inherit (svc.autoUpdate) interval randomizedDelay;
      period =
        periods.${interval}
          or (throw "flakelet ${name}: Darwin autoUpdate.interval must be minutely, hourly or daily");
      window = delayMinutes randomizedDelay;
      seed = builtins.hashString "sha256" "${host}/${name}";
    in
    if window > period then
      throw "flakelet ${name}: randomizedDelay exceeds ${interval} interval"
    else
      {
        period_minutes = if svc.autoUpdate.enable then period else 0;
        offset_minutes =
          if !svc.autoUpdate.enable || window == 0 then
            0
          else
            lib.mod (lib.fromHexString (builtins.substring 0 7 seed)) window;
        # Only inputs to this service's deployment trigger a configuration update.
        fingerprint = builtins.hashString "sha256" (
          builtins.toJSON {
            inherit (svc)
              flake
              output
              settings
              inputOverrides
              prebuilt
              ;
            inherit (cfg)
              nixpkgs
              adios
              flakeletLib
              extraModules
              credentials
              ;
          }
        );
      };
  runtimePath =
    path:
    path == null
    || (
      !builtins.hasContext path
      && builtins.match "/[A-Za-z0-9._+/@-]+" path != null
      && lib.all (
        part:
        !lib.elem part [
          ""
          "."
          ".."
        ]
      ) (lib.tail (lib.splitString "/" path))
      && path != builtins.storeDir
      && !lib.hasPrefix "${builtins.storeDir}/" path
    );
  validCredentials = lib.all runtimePath (lib.attrValues cfg.credentials);
  credentialError = "Flakelet credentials must be absolute runtime file names outside the Nix store.";
in
{
  options.services.flakelets.darwin = {
    uid = lib.mkOption {
      type = lib.types.ints.positive;
      default = 470;
      description = "Dedicated UID for the hidden _flakelet evaluator account.";
    };
    gid = lib.mkOption {
      type = lib.types.ints.positive;
      default = 470;
      description = "Dedicated GID for the _flakelet evaluator group.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.system == "aarch64-darwin";
        message = "Flakelet's system LaunchDaemons require Apple silicon.";
      }
      {
        assertion = validCredentials;
        message = credentialError;
      }
    ]
    ++ lib.mapAttrsToList (name: _: {
      assertion = builtins.match "[A-Za-z0-9][A-Za-z0-9_-]{0,127}" name != null;
      message = "Invalid Flakelet service name '${name}'.";
    }) cfg.services;

    users.knownUsers = [ account ];
    users.knownGroups = [ account ];
    users.groups.${account}.gid = cfg.darwin.gid;
    users.users.${account} = {
      inherit (cfg.darwin) uid gid;
      isHidden = true;
      home = cache;
      shell = "/usr/bin/false";
    };
    nix.settings.extra-allowed-users = lib.mkIf config.nix.enable [ account ];
    environment.systemPackages = [ cfg.package ];
    environment.etc."flakelet/config.json".source = cfg.configFile;
    # --machine can build configFile directly without forcing host assertions.
    services.flakelets.platformConfig =
      if !validCredentials then
        throw credentialError
      else
        {
          eval_user = account;
          cache_dir = cache;
          state_dir = "/var/lib/flakelet";
          runtime_dir = "/var/lib/flakelet-runtime";
          gcroot_dir = "/nix/var/nix/gcroots/flakelet";
          darwin = {
            inherit (cfg.darwin) uid gid;
            services = lib.mapAttrs schedule cfg.services;
          };
        };

    # nix-darwin waits for /nix/store before executing command. Including
    # the store path reloads the job only when its inputs actually change.
    launchd.daemons.flakelet-host = {
      command = lib.escapeShellArgs [
        (lib.getExe cfg.package)
        "--config"
        cfg.configFile
        "host-sync"
      ];
      environment.PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
      serviceConfig = {
        UserName = "root";
        RunAtLoad = true;
        StartCalendarInterval = { };
        ProcessType = "Background";
        StandardOutPath = "/var/log/flakelet-host.log";
        StandardErrorPath = "/var/log/flakelet-host.log";
      };
    };
  };
}
