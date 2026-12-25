# Service module reference

For a walk-through see [Writing a service](../guides/writing-a-service.md).

## Flake output

```
flakelets.<attr> = { types, promise, ... }: { options = { … }; result = promise ({ options, inputs }: { … }); }
```

An [adios](https://github.com/llakala/lladios) module. The outer function
receives adios itself (`types`, `promise`, `lib`, …). The host selects `<attr>` with
`output` (default `flakelets.default`); the value may also be an attrset
of such functions. flakelet loads it into a module tree next to
`/nixpkgs` and `/flakelet` and declares both as its `inputs` unless the
module declares `inputs` itself.

### `options`

Attrset of `{ type; default ? ; description ? ; example ? ; }`
with `types.*` from adios (`string`, `int`, `number`, `bool`, `listOf`,
`attrsOf`, `nullOr`, `struct`, `enum`, …). `default = promise
({ options, inputs }: …)` computes a default from other options or inputs.
Host `settings` are checked against the declarations before the result is
computed: unknown keys, type mismatches and missing options without a
default abort the update.

### `result`

`promise ({ options, inputs }: …)`, or a plain attrset when it needs neither.

Modules written for adisbladis/adios load unchanged: `impl = { options,
inputs }: …`, `defaultFunc`, `types.option` and `types.str` mean `result =
promise (…)`, `default = promise (…)`, `types.nullOr` and `types.string`.

| arg                            | value                                                                 |
| ------------------------------ | --------------------------------------------------------------------- |
| `options`                      | checked settings with defaults applied                                |
| `inputs.nixpkgs.pkgs`, `.lib`  | host nixpkgs (or `inputOverrides.nixpkgs`), one instance per batch    |
| `inputs.flakelet.name`         | entry name chosen by the host                                         |
| `inputs.flakelet.contracts`    | constructors for blessed export schemas, see [contracts](contracts.md) |
| `inputs.flakelet.storePath`    | `string -> string`: add string context to a `/nix/store/…` path from settings so the build depends on it |
| `inputs.flakelet.extraModules` | list from `services.flakelets.extraModules`, imported                 |

## Result value

The target package set selects the format. For Apple silicon, see
[LaunchDaemon artifacts](launchd.md). The following options describe Linux.

All keys optional. Unknown keys are errors. At least one unit, package or
drop-in must result.

| key             | type                                  |
| --------------- | ------------------------------------- |
| `services`      | attrsOf *service*                     |
| `sockets`       | attrsOf *unit* + `socketConfig`       |
| `timers`        | attrsOf *unit* + `timerConfig`        |
| `targets`       | attrsOf *unit*                        |
| `paths`         | attrsOf *unit* + `pathConfig`         |
| `generators`    | attrsOf string or derivation (executable), see [Generators](../guides/writing-a-service.md#generators) |
| `packages`      | list of derivations, see [Host extensions](#host-extensions) |
| `dropins`       | `{ tmpfiles ? ; polkit ? ; }`, each the text of one file |
| `healthCheck`   | string or derivation (executable path) |
| `dumpScript`    | string or derivation                  |
| `restoreScript` | string or derivation                  |
| `exports`       | attrsOf JSON-serialisable; derivations allowed and replaced by out paths |

### Unit naming

Attribute `${name}` → `<name>.<type>`. Any other attribute `foo` →
`<name>-foo.<type>`. flakelet refuses to activate a unit name already owned
by another managed service or by the host.

### *unit* (common to all types)

| key                                                                                        | rendered as               |
| ------------------------------------------------------------------------------------------ | ------------------------- |
| `description`                                                                              | `[Unit] Description=`     |
| `documentation`                                                                            | `[Unit] Documentation=`   |
| `after` `before` `wants` `requires` `requisite` `bindsTo` `partOf` `conflicts` `onFailure` | corresponding `[Unit]` key, list of strings |
| `unitConfig`                                                                               | extra `[Unit]` keys       |
| `wantedBy` `requiredBy`                                                                    | `[Install]`               |

`*Config` values: string, number, bool, path, derivation, or a list of
those (rendered as repeated keys).

### *service*

*unit* plus:

| key             | rendered as                                   |
| --------------- | --------------------------------------------- |
| `serviceConfig` | `[Service]`                                   |
| `environment`   | attrsOf scalar → `Environment=` lines         |
| `path`          | list of packages/strings → prepended to `PATH` (coreutils etc. are appended like NixOS) |

### Sugar units

| key             | generates          | `serviceConfig` defaults                                              | requires                          |
| --------------- | ------------------ | --------------------------------------------------------------------- | --------------------------------- |
| `healthCheck`   | `services.health`  | `Type=oneshot`, main unit's `User`/`Group`/`DynamicUser`/`StateDirectory`, `TimeoutStartSec=1min` | —                                 |
| `dumpScript`    | `services.dump`    | `Type=oneshot`, main unit's identity as above                         | `StateDirectory=` on `services.${name}` |
| `restoreScript` | `services.restore` | same                                                                  | same                              |

"Main unit" is `services.${name}`. With `DynamicUser=true` the sugar sets
`User=<name>` so systemd assigns the same uid. Each sugar is mutually
exclusive with defining the corresponding `services.<key>` yourself.

### Host extensions

Linux only. They belong to the generation like units do: a switch, a
rollback, `disable` and `remove` change them together with the units, and
`flakelet boot` restores them after a reboot.

| key                | linked to                              | effect |
| ------------------ | -------------------------------------- | ------ |
| `packages`         | `/run/flakelet/profiles/<name>`        | commands, man pages and completions of the packages, merged with those of all other services into `/run/flakelet/sw`, which the NixOS module puts on `PATH` |
| `dropins.tmpfiles` | `/run/tmpfiles.d/<name>.conf`          | [tmpfiles.d](https://www.freedesktop.org/software/systemd/man/latest/tmpfiles.d.html) lines, created before any unit starts |
| `dropins.polkit`   | `/run/polkit-1/rules.d/<name>.rules`   | polkit rules, read by polkitd in file name order together with the host's |

Units keep naming store paths. `packages` is for people and other programs.
When two services ship the same file, the service whose name sorts first
provides it and flakelet logs the other. The host's own packages come
before `/run/flakelet/sw` on `PATH`.

Removing a tmpfiles drop-in does not delete what it created. flakelet
refuses to replace a file in these directories that it did not link.

## Activation semantics

- All units of the previous generation are stopped in one job, disabled
  and unlinked before the new ones are linked. For templates that means
  every loaded instance. Units with `restartIfChanged = false` that exist
  in both generations are skipped here. `remove` stops them regardless.
- `failed` states are reset, then units with an `[Install]` section are
  enabled and started, including listed `instances`.
- Units without one, and template instances not in `instances`, are left
  to socket/timer/dependency activation.
- [Host extensions](#host-extensions) are linked with the units and
  unlinked with them. Any change to them is a new generation and restarts
  the units.
- `generators.<g>` is linked to `/run/systemd/system-generators/<name>-<g>`
  and runs on the same `daemon-reload`. Every instance systemd then knows
  of a template with an `[Install]` section is started.
- After switching, `<name>-health.service` is started if present. A failed
  start job, or any unit of the entry in `failed` state, rolls back.
- `<name>-dump.service` / `<name>-restore.service` are never started by
  activation, only by `export` / `import`.

## Derived state description

Written to `state.json` in the artifact, from `serviceConfig` only:

| source                                         | becomes                                                |
| ---------------------------------------------- | ------------------------------------------------------ |
| `StateDirectory=` of every service unit        | folder `/var/lib/<first component>`, owner from that unit; main unit wins on duplicates |
| `User=` / `Group=` / `DynamicUser=`            | folder owner; `dynamic = true` means extract root-owned |
| `exports.state.extraFolders`                   | extra absolute non-store paths, owner = main unit, requires static `User=` |
| presence of `services.dump` / `services.restore` | `dump` / `restore` unit names                        |

`CacheDirectory=`, `RuntimeDirectory=`, `LogsDirectory=` are ignored.

## Artifact layout

```
/nix/store/…-flakelet-<name>/
  meta.json      schema version, name, flake_url, rev, settings hash
  units/         rendered unit files
  generators/    optional, <name>-<g> executables
  run/           optional, links below /run: tmpfiles.d/<name>.conf,
                 polkit-1/rules.d/<name>.rules, flakelet/profiles/<name>
  exports.json   optional
  state.json     folders, owners, dump/restore unit names
```

`flakelet activate <name> <path>` and `services.<name>.prebuilt` consume
this directly.
