# flakelet.lib, instantiated per service entry and consumed by the driver
# expression. Service modules follow the adios (lladios) module shape:
#
#   flakelets.default = { types, promise, ... }: {
#     options = {
#       port = { type = types.number; default = 8000; description = "..."; };
#     };
#     result = promise ({ options, inputs }: {
#       services.${inputs.flakelet.name} = {
#         description = "My service";
#         wantedBy = [ "multi-user.target" ];
#         serviceConfig.ExecStart = "${inputs.nixpkgs.pkgs.myservice}/bin/serve";
#       };
#     });
#   };
{
  pkgs,
  name,
  adios,
}:
let
  lib = pkgs.lib;
  adiosLib = import adios;
  # The *Config sections stay freeform attrsets.
  t = adiosLib.types;
  # Type names that modules written for adisbladis/adios still use.
  moduleArgs = adiosLib // {
    types = t // {
      option = t.nullOr;
      str = t.string;
    };
  };

  scalar = t.union [
    t.string
    t.number
    t.bool
    t.path
    t.derivation
  ];
  value = t.union [
    scalar
    (t.listOf scalar)
  ];
  strings = t.listOf t.string;
  script = t.union [
    t.derivation
    t.string
  ];
  # Exports end up in builtins.toJSON; reject unserializable values early.
  jsonError =
    v:
    if v == null || lib.isString v || lib.isBool v || builtins.isInt v || builtins.isFloat v then
      null
    else if lib.isDerivation v then
      null
    else if lib.isList v then
      lib.foldl' (acc: x: if acc != null then acc else jsonError x) null v
    else if lib.isAttrs v then
      lib.foldl' (acc: x: if acc != null then acc else jsonError x) null (lib.attrValues v)
    else
      "in exports: value of type '${builtins.typeOf v}' is not JSON-serializable";
  jsonValue = t.new {
    name = "jsonValue";
    verify = v: jsonError v == null;
    explain = jsonError;
  };
  configSection = t.attrsOf value;

  # NixOS-named dependency options -> [Unit] keys.
  unitKeys = {
    after = "After";
    before = "Before";
    wants = "Wants";
    requires = "Requires";
    requisite = "Requisite";
    bindsTo = "BindsTo";
    partOf = "PartOf";
    conflicts = "Conflicts";
    onFailure = "OnFailure";
  };

  # All members optional, unknown keys hard errors (a typo like
  # `serviceconfig` must not produce a unit without an ExecStart).
  unitType =
    kind: extra:
    (t.struct "module ${kind}" (
      lib.mapAttrs (_: _: strings) unitKeys
      // {
        description = t.string;
        documentation = strings;
        wantedBy = strings;
        requiredBy = strings;
        unitConfig = configSection;
        # `foo@` templates only: instances flakelet enables and starts.
        instances = strings;
      }
      // extra
    )).override
      {
        total = false;
        unknown = false;
      };
  argsType =
    (t.struct "module" {
      services = t.attrsOf (
        unitType "service" {
          serviceConfig = configSection;
          restartIfChanged = t.bool;
          environment = t.attrsOf scalar;
          path = t.listOf (
            t.union [
              t.derivation
              t.string
              t.path
            ]
          );
        }
      );
      sockets = t.attrsOf (unitType "socket" { socketConfig = configSection; });
      timers = t.attrsOf (unitType "timer" { timerConfig = configSection; });
      targets = t.attrsOf (unitType "target" { });
      paths = t.attrsOf (unitType "path" { pathConfig = configSection; });
      generators = t.attrsOf script;
      packages = t.listOf t.derivation;
      dropins = (t.struct "dropins" (lib.mapAttrs (_: _: t.string) dropinFiles)).override {
        total = false;
        unknown = false;
      };
      healthCheck = script;
      dumpScript = script;
      restoreScript = script;
      exports = t.attrsOf jsonValue;
    }).override
      {
        total = false;
        unknown = false;
      };
  check =
    type: v:
    let
      err = type.inspect v;
    in
    if err == null then v else fail "in module: ${err}";

  # Where each kind of drop-in is linked below /run, one file per entry.
  # flakelet-core only links into directories it knows.
  dropinFiles = {
    tmpfiles = "tmpfiles.d/${name}.conf";
    polkit = "polkit-1/rules.d/${name}.rules";
  };

  # mkValueStringDefault aborts on attrsets, so derivations (e.g. a package
  # as ExecStart) are stringified explicitly.
  toValue = v: if lib.isDerivation v then toString v else lib.generators.mkValueStringDefault { } v;
  toINI = lib.generators.toINI {
    listsAsDuplicateKeys = true;
    mkKeyValue = lib.generators.mkKeyValueDefault { mkValueString = toValue; } "=";
  };
  section =
    header: attrs:
    lib.optionalString (attrs != { }) (toINI {
      ${header} = attrs;
    });

  unitSection =
    def:
    lib.optionalAttrs (def ? description) { Description = def.description; }
    # Read by flakelet like NixOS' switch-to-configuration reads it.
    // lib.optionalAttrs (!(def.restartIfChanged or true)) { X-RestartIfChanged = false; }
    // lib.optionalAttrs (def ? documentation) { Documentation = def.documentation; }
    // lib.concatMapAttrs (opt: key: lib.optionalAttrs (def ? ${opt}) { ${key} = def.${opt}; }) unitKeys
    // (def.unitConfig or { });

  installSection =
    def:
    lib.optionalAttrs (def ? wantedBy) { WantedBy = def.wantedBy; }
    // lib.optionalAttrs (def ? requiredBy) { RequiredBy = def.requiredBy; };

  # `services.<name>` keeps the entry name, everything else is prefixed, which
  # makes the flakelet multi-instance capable and satisfies flakelet's rule
  # that unit names start with the entry name.
  unitName =
    key:
    if key == name then
      name
    else if key == "@" then
      "${name}@"
    else
      "${name}-${key}";
  isTemplate = lib.hasSuffix "@";
  instanceName = i: builtins.match "[A-Za-z0-9:_.\\-]+" i != null;

  renderGroup =
    suffix: extraSections: defs:
    lib.concatMapAttrs (
      key: def:
      let
        base = unitName key;
        file = "${base}${suffix}";
        instances = def.instances or [ ];
        # systemd takes the unit name from the resolved file, and store path
        # names cannot contain "@", so the file sits inside a directory.
        drv = pkgs.writeTextFile {
          name = lib.replaceStrings [ "@" ] [ "_" ] file;
          destination = "/${file}";
          text = section "Unit" (unitSection def) + extraSections def + section "Install" (installSection def);
        };
        path = "${drv}/${file}";
      in
      if instances != [ ] && !isTemplate key then
        fail "${file}: instances needs a template unit (name ending in @)"
      else if !lib.all instanceName instances then
        fail "${file}: invalid instance name in ${builtins.toJSON instances}"
      else
        { ${file} = path; }
        // lib.listToAttrs (map (i: lib.nameValuePair "${base}${i}${suffix}" path) instances)
    ) defs;

  serviceSection =
    def:
    let
      # NixOS' baseline, so ported scripts keep working.
      path = (def.path or [ ]) ++ [
        pkgs.coreutils
        pkgs.findutils
        pkgs.gnugrep
        pkgs.gnused
        pkgs.systemdMinimal
      ];
      env = {
        PATH = "${lib.makeBinPath path}:${lib.makeSearchPathOutput "bin" "sbin" path}";
      }
      // (def.environment or { });
    in
    section "Service" (
      # exec instead of systemd's simple: a missing binary or User= then
      # fails the start job and with it the deploy.
      {
        Type = "exec";
      }
      // (def.serviceConfig or { })
      // {
        # toJSON escapes quotes and backslashes in values.
        Environment =
          lib.mapAttrsToList (k: v: builtins.toJSON "${k}=${toValue v}") env
          ++ lib.toList (def.serviceConfig.Environment or [ ]);
      }
    );

  fail = msg: throw "flakelet ${name}: ${msg}";
  isTrue =
    v:
    lib.elem v [
      true
      "yes"
      "true"
      "on"
      "1"
      1
    ];
in
rec {
  inherit (moduleArgs) types;

  # The service module becomes /<name> in an adios tree next to /nixpkgs
  # and /flakelet, which it gets as inputs unless it declares its own.
  evalModule =
    def:
    {
      settings,
      extraModules ? [ ],
    }:
    let
      m =
        if lib.isFunction def then
          def moduleArgs
        else
          fail "the module must be a function: { types, promise, ... }: { options, result }";
      # adisbladis/adios spellings (defaultFunc, impl) stay valid, so existing
      # services load unchanged and without deprecation warnings.
      legacyOption =
        o:
        if o ? options then
          o // { options = lib.mapAttrs (_: legacyOption) o.options; }
        else if o ? defaultFunc then
          removeAttrs o [ "defaultFunc" ] // { default = adiosLib.promise o.defaultFunc; }
        else
          o;
      declared = lib.mapAttrs (_: legacyOption) (m.options or { });
      body =
        if m ? impl then
          m.impl
        else if m.result.__adiosPromise or false then
          m.result.resolve
        else
          _: m.result;
      unknown = lib.filter (k: !(declared ? ${k})) (lib.attrNames settings);
      # adios leaves these unset, a service wants an error naming the key.
      missing = lib.filter (
        k:
        let
          o = declared.${k};
        in
        !(settings ? ${k} || o ? default || o ? options || o.type.verify null)
      ) (lib.attrNames declared);
      nullDefaults = lib.mapAttrs (_: _: null) (
        lib.filterAttrs (k: o: !(settings ? ${k} || o ? default || o ? options)) declared
      );
      # Settings become the option defaults, so adios checks them like any
      # other value.
      withSettings =
        options: values:
        options
        // lib.mapAttrs (
          k: v:
          let
            o = options.${k};
          in
          if o ? options then o // { options = withSettings o.options v; } else o // { default = v; }
        ) values;
      given = type: default: { inherit type default; };
      tree = adiosLib.eval {
        modules = {
          nixpkgs.options = {
            pkgs = given t.attrs pkgs;
            lib = given t.attrs lib;
          };
          flakelet.options = {
            name = given t.string name;
            contracts = given t.attrs contracts;
            storePath = given t.function storePath;
            extraModules = given (t.listOf t.attrs) extraModules;
          };
          # Flakelet calls the result itself. An adios module with a result
          # gets callable options, which a service cannot serialize.
          ${name} =
            removeAttrs m [
              "impl"
              "result"
            ]
            // {
              options = withSettings declared (nullDefaults // settings);
              inputs = {
                nixpkgs.from = { parent }: parent.nixpkgs;
                flakelet.from = { parent }: parent.flakelet;
              }
              // (m.inputs or { });
            };
        };
      };
      svc = tree.modules.${name};
    in
    if !(m ? result || m ? impl) then
      fail "the module has no result"
    else if unknown != [ ] then
      fail "unknown setting(s) ${lib.concatStringsSep ", " unknown}; the module declares ${
        if declared == { } then "none" else lib.concatStringsSep ", " (lib.attrNames declared)
      }"
    else if missing != [ ] then
      fail "missing required setting(s) ${lib.concatStringsSep ", " missing}"
    else
      # The result may never touch options, the settings must still be checked.
      builtins.deepSeq svc.options (
        render (
          body (
            builtins.intersectAttrs (builtins.functionArgs body) {
              inherit (svc) options inputs results;
            }
          )
        )
      );

  # The target, including in an off-machine build, selects the service contract.
  render =
    if pkgs.stdenv.hostPlatform.isDarwin then
      import ./launchd.nix {
        inherit
          pkgs
          name
          t
          check
          jsonValue
          script
          fail
          ;
      }
    else
      renderSystemd;

  renderSystemd =
    args:
    let
      a = check argsType args;
      main = a.services.${name}.serviceConfig or { };
      # Sugar units run as the main unit's user so probes reach 0660 sockets
      # and dump/restore reach the state. systemd keys dynamic users by name,
      # so an explicit User= yields the same uid.
      identity =
        lib.optionalAttrs (isTrue (main.DynamicUser or false)) { User = name; }
        // builtins.intersectAttrs {
          User = 1;
          Group = 1;
          DynamicUser = 1;
          StateDirectory = 1;
        } main;
      sugar =
        key: opt:
        {
          needsState ? true,
          extra ? { },
        }:
        if !(a ? ${opt}) then
          { }
        else if a ? services.${key} then
          fail "${opt} and services.${key} are mutually exclusive"
        else if needsState && !(main ? StateDirectory) then
          fail "${opt} needs services.${name} with a StateDirectory= to read and write"
        else
          {
            ${key} = {
              description = "${key} for ${name}";
              serviceConfig = {
                Type = "oneshot";
                ExecStart = a.${opt};
              }
              // identity
              // extra;
            };
          };
      services =
        (a.services or { })
        // sugar "health" "healthCheck" {
          needsState = false;
          extra.TimeoutStartSec = "1min";
        }
        // sugar "dump" "dumpScript" { }
        // sugar "restore" "restoreScript" { };
      units =
        renderGroup ".service" serviceSection services
        // renderGroup ".socket" (def: section "Socket" (def.socketConfig or { })) (a.sockets or { })
        // renderGroup ".timer" (def: section "Timer" (def.timerConfig or { })) (a.timers or { })
        // renderGroup ".target" (_: "") (a.targets or { })
        // renderGroup ".path" (def: section "Path" (def.pathConfig or { })) (a.paths or { });
      # Links below /run: the drop-ins and, for `packages`, the profile.
      run =
        lib.mapAttrs' (
          kind: text:
          lib.nameValuePair dropinFiles.${kind} (pkgs.writeText (baseNameOf dropinFiles.${kind}) text)
        ) (a.dropins or { })
        // lib.optionalAttrs (a.packages or [ ] != [ ]) {
          "flakelet/profiles/${name}" = pkgs.buildEnv {
            name = "flakelet-${name}-profile";
            paths = a.packages;
          };
        };
    in
    if units == { } && run == { } then
      fail "no units, packages or drop-ins defined"
    else
      {
        inherit units run;
        generators = lib.mapAttrs' (
          g: exe:
          if builtins.match "[A-Za-z0-9_-]+" g == null then
            fail "generator name ${g} must match [A-Za-z0-9_-]+"
          else
            # systemd runs generators with an empty environment.
            lib.nameValuePair "${name}-${g}" "${pkgs.writeShellScript "${name}-${g}" ''
              export PATH=${lib.makeBinPath [ pkgs.coreutils ]}
              exec ${exe} "$@"
            ''}"
        ) (a.generators or { });
        state = deriveState services (a.exports.state or { });
      }
      // lib.optionalAttrs (a ? exports) { inherit (a) exports; };

  deriveState =
    services: declared:
    let
      d = check ((t.struct "exports.state" { extraFolders = t.listOf t.string; }).override {
        total = false;
        unknown = false;
      }) declared;
      extraFolders = d.extraFolders or [ ];
      words =
        v:
        if lib.isList v then
          lib.concatMap words v
        else
          lib.filter (s: s != "") (lib.splitString " " (toString v));
      owner = sc: rec {
        dynamic = isTrue (sc.DynamicUser or false);
        user = sc.User or (if dynamic then name else "root");
        # null: the user's login group, resolved by chown on the target.
        group = sc.Group or null;
      };
      fromUnit =
        key:
        let
          sc = services.${key}.serviceConfig or { };
        in
        # StateDirectory=a:b makes b a symlink to a. Only a holds data.
        map (dir: owner sc // { path = "/var/lib/${lib.head (lib.splitString ":" dir)}"; }) (
          words (sc.StateDirectory or [ ])
        );
      main = services.${name}.serviceConfig or { };
      # Main unit first so a StateDirectory shared with a helper unit is
      # attributed to it. listToAttrs keeps the first occurrence per path.
      keys =
        lib.optional (services ? ${name}) name
        ++ lib.attrNames (
          removeAttrs services [
            name
            "dump"
            "restore"
            "health"
          ]
        );
      folders =
        lib.concatMap fromUnit keys
        ++ map (
          path:
          owner main
          // {
            inherit path;
            dynamic = false;
          }
        ) extraFolders;
    in
    if lib.any (p: !(lib.hasPrefix "/" p) || lib.hasPrefix builtins.storeDir p) extraFolders then
      fail "exports.state.extraFolders must be absolute non-store paths"
    else if extraFolders != [ ] && (owner main).dynamic then
      fail "exports.state.extraFolders needs a static User= on services.${name}"
    else
      {
        # First claim per path wins and order is kept. The archive is positional.
        folders = lib.foldl' (
          acc: f: if lib.any (g: g.path == f.path) acc then acc else acc ++ [ f ]
        ) [ ] folders;
        dump = if services ? dump then "${name}-dump.service" else null;
        restore = if services ? restore then "${name}-restore.service" else null;
      };

  # Blessed contract constructors; the JSON shape is the interface
  # (contracts/*.json), these only check it at evaluation time.
  contracts.http =
    args:
    let
      v = {
        paths = [ "/" ];
        websockets = false;
        maxBodySize = "1m";
        readTimeout = "60s";
        buffering = true;
        extra = { };
      }
      // args;
      type =
        (t.struct "http/v1" {
          host = t.string;
          upstream = t.string;
          paths = t.listOf t.string;
          websockets = t.bool;
          maxBodySize = t.string;
          readTimeout = t.string;
          buffering = t.bool;
          # Non-portable escape hatch, keyed by webserver implementation.
          extra = t.attrsOf t.string;
        }).override
          { unknown = false; };
      err = type.inspect v;
    in
    if err == null then v else fail "in contracts.http: ${err}";

  # Turn a bare store path string from the settings into a string with context,
  # so the built artifact really depends on it. builtins.storePath is banned in
  # pure evaluation; appendContext is the pure-mode equivalent.
  storePath =
    p:
    let
      s = builtins.unsafeDiscardStringContext (toString p);
    in
    if !lib.hasPrefix "${builtins.storeDir}/" s then
      fail "storePath: ${s} is not a store path"
    else
      builtins.appendContext s { ${s}.path = true; };
}
