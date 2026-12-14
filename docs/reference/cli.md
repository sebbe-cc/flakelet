# CLI reference

`flakelet [--config <file>] <command> [options]`. Default config is
`/etc/flakelet/config.json`. Mutating commands need root. Use an ordinary
account for `check`, `build` and `driver`. On macOS, reading local service
status also requires root. `flakelet <command> --help` prints the
same information with examples.

## Deploying

A new revision can create a **metadata-only generation**. Flakelet records
the new provenance and GC roots without provisioning, publishing exports,
switching jobs or running probes when the runtime payload, exports and state
declaration are unchanged. The log says `recording metadata-only generation`.
The generation counts toward retention and can be rolled back.

On Linux this compares resolved unit and generator paths, including health
units. On macOS it compares the plist and probe, and checks that the expected
job is running with the same installed plist. Changed payloads, imports and
forced updates use normal activation. Use `update --force` when you need to
reapply an unchanged service.

| command | does |
| ------- | ---- |
| `update [<name>…] [--force] [--no-wait] [--offline-fallback] [--no-refresh] [--flake <ref>] [--by-file <file>]` | resolve, evaluate, build, activate. No names = all entries plus `reconcile`. `--force` retries a [held](files.md#statejson) entry. `--no-wait` fails instead of waiting for another flakelet process. `--offline-fallback`: see exit status. `--no-refresh` uses cached flake metadata. `--flake` deploys one entry from another ref once; the next plain update reverts. `--by-file` records an orchestrator as the cause ([`changed.by`](files.md#statejson)). |
| `deploy <name> --flake <ref> [--settings <file>] [--output <attr>] [update options]` | register a manual entry in `/var/lib/flakelet/<name>/service.json` and update it |
| `activate <name> <store path>` | register and start a prebuilt artifact, no evaluation |
| `rollback <name>` | switch to the previous generation; the next update rolls forward again |
| `disable <name> [-m <reason>]` | stop and unlink the units and mark the entry [disabled](files.md#statejson). Updates, host activation and reboots leave it alone |
| `enable <name>` | clear the mark and start the current generation. No evaluation, works offline |
| `lock <name>` / `unlock <name>` | pin to / release the currently resolved revision |
| `remove [--purge] <name>` | stop, unlink, delete generations and bookkeeping, delete the exports file. State folders are kept and listed; `--purge` empties them |
| `reconcile` | remove declarative entries no longer in config.json |
| `gc [--keep <n>]` | prune generations beyond `keepGenerations` (or `<n>`) for all entries |
| `boot` | relink current generations; run by `flakelet-boot.service` |
| `host-sync` | macOS only. Reconcile declarations, restore enabled generations at boot and apply due changes. See [the host job](launchd.md#configure-a-mac). |

## Inspecting

| command | does |
| ------- | ---- |
| `status [<name>…] [--json]` | generation, revision, held/degraded/disabled, lock holder, `export_blockers`, missing providers. With names also each unit and template instance with its state |
| `diff <name> [--no-refresh]` | `nix store diff-closures` between running generation and a fresh evaluation |
| `driver [<name>…] [--machine <m> [--flake <ref>]]` | print the generated driver expression |

## Off-machine / CI

| command | does |
| ------- | ---- |
| `check [<name>…] [--build] [--gc-roots-dir <dir>] [--machine <m> [--flake <ref>]]` | evaluate without touching state; `--build` also builds; warns about `requires.*` claims without provider |
| `build <name>… [--out-link <dir>] [--machine <m> [--flake <ref>]]` | like `check --build` with result symlinks (default dir `.`) |

`--machine <m>` selects `nixosConfigurations.<m>` in the flake supplied
with `--flake` (the current directory by default). `--machine darwin:<m>`
selects `darwinConfigurations.<m>`. Both build only
`config.services.flakelets.configFile` before evaluating the requested services.
Use one of `--config` and `--machine`. Manual entries are local to the host.

## Moving state

| command | does |
| ------- | ---- |
| `export <name> [-o <file>\|-] [--to <host>] [--copy] [--dry-run]` | stop units, run `<name>-dump.service` and provider dump hooks, tar `StateDirectory=` folders, write zstd tar to stdout or `<file>`, then leave the entry disabled (`--to` labels the reason). `--copy` starts the units again instead. `--dry-run` prints the would-be `meta.json` or the blockers |
| `import <file>\|- [--name <n>] [--settings <file>] [--replace] [update options]` | build pinned to the exported revision, verify target folders are empty (or clear them with `--replace`, providers see `FLAKELET_REPLACE=1`), disable the entry, extract, run provider restore hooks and `<name>-restore.service`, activate. A failure after extraction empties the folders and leaves the entry disabled. Uses an existing/declared entry if present (then `--settings` is ignored), else registers a manual one from the archived flake ref with `--settings` (default none). `--name` imports as a clone |

See [Moving a service](../guides/moving-a-service.md).

## Exit status

Non-zero on any failure, including a deploy that was rolled back. A
disabled entry is not a failure. Network
errors exit 75 (`EX_TEMPFAIL`) so a service manager can retry just those;
with `--offline-fallback` and an existing generation they exit 0 and mark
the entry degraded instead.
