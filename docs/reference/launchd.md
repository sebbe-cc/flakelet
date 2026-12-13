# LaunchDaemon artifacts

For `aarch64-darwin`, a [service module](service-module.md) returns one
system-wide LaunchDaemon. The host still selects `flakelets.<attr>` and
supplies settings. A shared module can branch in `impl` on
`inputs.nixpkgs.pkgs.stdenv.hostPlatform.isDarwin`.

Building an artifact leaves launchd untouched. Local activation uses the
system domain and requires root. Flakelet never installs a login agent.

```nix
impl = { inputs, ... }: {
  launchd = {
    ProgramArguments = [ "${inputs.nixpkgs.pkgs.coreutils}/bin/sleep" "600" ];
    UserName = "nobody";
    KeepAlive = true;
  };
};
```

## Job settings

The renderer accepts these keys under `launchd`. Unknown keys fail
evaluation, including `Label`. At least one of `RunAtLoad` and `KeepAlive`
must be true.

| Key | Value |
| --- | --- |
| `ProgramArguments` | Required list of strings. The first is an absolute executable path. Pass each argument separately. |
| `UserName` | Required host account name. |
| `GroupName` | Optional host group name. |
| `RunAtLoad`, `KeepAlive` | Optional booleans. |
| `EnvironmentVariables` | Optional string values keyed by shell identifiers except `_module`, which the plist serializer omits. |
| `WorkingDirectory`, `StandardOutPath`, `StandardErrorPath` | Optional absolute paths on the host. |

The host provisions accounts and writable directories. Keep secrets out
of the plist and Nix store. Use runtime file paths for credentials.
Arguments, paths and environment values exclude control characters.

Two optional siblings of `launchd` are supported.

- `healthCheck` is an absolute executable path or an executable derivation
  such as `pkgs.writeShellScript`. Put retry logic and arguments in the
  script. The runtime must execute the probe under the job's identity and
  enforce a timeout of at most 60 seconds. Exit zero signals readiness.
- `exports` carries the same JSON metadata and store references as on
  Linux. Darwin rejects `exports.state`, dump and restore scripts, systemd
  unit declarations and generators.

## Files consumed by the runtime

Both `lib.buildArtifact` and the generated runtime driver use this layout
for an entry named `web`.

```text
meta.json
units/cc.sebbe.flakelet.web.plist
state.json
health.json    (optional)
exports.json   (optional)
```

- `meta.json` contains `version` 1, `name`, `flake_url`, `flake_rev`,
  `settings_hash` and `system` set to `aarch64-darwin`.
- `units/` contains exactly one XML plist. The label is
  `cc.sebbe.flakelet.<name>`. The name is 1–128 ASCII characters,
  begins with a letter or digit and otherwise permits letters, digits,
  underscores and hyphens.
- `state.json` contains `{"folders":[],"dump":null,"restore":null}`.
- `health.json` contains `{"argv":["/nix/store/…-check-web"],"timeout_seconds":60}`.
  The probe runs directly, with no shell parsing.

The CLI validates the target, label, job, identity and probe on the Mac.
The artifact must resolve to a directory in the Nix store. Executables
must be in the store or in the system bin or sbin directories. Log files
and their parent directories must be root-controlled. As with systemd
services, deploy only trusted code. A job that specifies `root` runs as root.

## Manage a job

Supply a host configuration with `--config` or use
`/etc/flakelet/config.json`. It must include the Adios and Flakelet library
paths. For a service called `web`, set `artifact` to its prebuilt store
path. The commands below show the lifecycle operations.

```sh
sudo flakelet activate web "$artifact"
sudo flakelet status web --json
sudo flakelet rollback web
sudo flakelet disable web
sudo flakelet enable web
sudo flakelet remove web
```

Rollback requires an older retained generation. The host keeps ownership
of application data. macOS rejects `import`, `export` and `remove --purge`.

The CLI places the plist in `<runtime_dir>/launchd` under
`/var/lib/flakelet-runtime` by default. It checks the registered path in
`launchctl print` before unloading a label. A host-owned job with the
same label blocks activation. The CLI waits for a stable process and runs
the probe as the configured user and group. A changed PID during the probe
fails the switch.

The previous generation remains committed until readiness succeeds. A
failure restores the previous job and exports and puts the candidate on
hold. On a first failure there is no previous job, so the CLI removes
the candidate. If recovery fails, the pending record and both generations
remain for a retry. Inspect `status --json` and correct the reported cause
before retrying. `flakelet boot` or the next locked operation on that
service recovers an interrupted switch. Use `update --force` to retry a
held artifact.

The host must run `flakelet boot` after the Nix store becomes available
at startup. It restores enabled jobs from local generations. This CLI
does not install boot or scheduled update jobs.

## Try the example

The [loopback HTTP example](../../templates/launchd/flake.nix) includes
a probe and a port export. On an Apple silicon Mac, run the check from
the repository root and lint the generated files with Apple's parser.

```sh
out=$(nix build --no-link --print-out-paths .#checks.aarch64-darwin.launchd)
/usr/bin/plutil -lint "$out"/prebuilt/units/*.plist "$out"/runtime/units/*.plist "$out"/escaped.plist
```

To exercise the system domain on a test Mac, run
`python3 tests/launchd-lifecycle.py` as a regular user with non-interactive
sudo. The test builds local fixtures, starts a uniquely named loopback
daemon as `_www`, and interrupts its own updater to exercise recovery.
It cleans up its own label and temporary state at exit.
