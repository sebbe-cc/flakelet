# LaunchDaemon artifacts

For `aarch64-darwin`, a [service module](service-module.md) returns one
system-wide LaunchDaemon. The host still selects `flakelets.<attr>` and
supplies settings. A shared module can branch in its result on
`inputs.nixpkgs.pkgs.stdenv.hostPlatform.isDarwin`.

Building an artifact leaves launchd untouched. Local activation uses the
system domain and requires root. Flakelet never installs a login agent.

```nix
result = promise ({ inputs, ... }: {
  launchd = {
    ProgramArguments = [ "${inputs.nixpkgs.pkgs.coreutils}/bin/sleep" "600" ];
    UserName = "nobody";
    KeepAlive = true;
  };
});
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

## Configure a Mac

Import the fork's `darwinModules.flakelet` (also exported as
`darwinModules.default`) in a nix-darwin configuration. One example
uses the local service template and the host's nixpkgs.

```nix
{ inputs, ... }:
{
  imports = [ inputs.flakelet.darwinModules.flakelet ];
  services.flakelets = {
    enable = true;
    nixpkgs = inputs.nixpkgs.outPath;
    services.web = {
      flake = "path:${inputs.flakelet}/templates/launchd";
      settings.port = 9101;
      autoUpdate = {
        enable = true;
        interval = "minutely";
        randomizedDelay = "0";
      };
    };
  };
}
```

The hidden evaluator account and group are both named `_flakelet`.
Reserve their IDs on the host. The defaults are 470 for both. Override
`services.flakelets.darwin.uid` and `.gid` for hosts that already use them.
When Nix is managed externally, ensure the daemon allows this account.
The host job verifies both IDs, creates its private cache in
`/var/lib/flakelet-cache` and rejects an incorrect owner, symlink or
group/other access. Fetching and evaluation run as the evaluator.
Privileged store operations and launchd registration stay with the host.

Use absolute runtime paths for `services.flakelets.credentials`. For
example, `credentials.sshKeyFile = "/run/agenix/flakelet-key";`. Make
credential files accessible to the evaluator and keep secret values out
of Nix settings. Never supply a path literal that copies a secret into
the store.

### Boot and updates

The host job `org.nixos.flakelet-host` (with the default label prefix)
waits for the Nix volume. On a new boot session it removes withdrawn
declarations, then restores the committed, enabled generations locally.
An existing installation defers fetching until a later tick. A fresh
installation can deploy its first declarations immediately.

The job runs on load, on a changed host job definition and once per
minute. It serializes deliveries and uses the CLI's existing locks for
service operations. The last applied service definitions and schedule
times live in `/var/lib/flakelet/host.json`. A changed service definition
triggers one update even if its timer is disabled. A change to shared
evaluation inputs can affect multiple services. Removing a declaration
removes the job and its generation roots. Keep Flakelet enabled while
withdrawing the last service so the host can reconcile it.

To decommission the host job, apply the empty declaration set first.
Confirm the service labels, exports and generation roots have gone, then
disable the module in a second switch. The host owns the evaluator account
and application data. The nix-darwin version in the test fixture skips
automatic deletion of accounts with IDs at or below 501, including the
default evaluator ID. The [disposable VM test](../guides/darwin-release.md)
reserves a higher ID and explicitly retires that test account.

With `autoUpdate.enable = true`, choose `minutely`, `hourly` or
`daily` (default). Hourly and daily windows start on UTC boundaries.
The stable per-host, per-service offset lies in the half-open interval
from zero to `randomizedDelay`. Zero means no delay. Supply `0` or a
whole-minute duration such as `60s`, `15min` or `1h`, no longer than
the interval. The default is zero for minutely and one hour otherwise.
Missed intervals coalesce on the next tick. A failed fetch leaves the
last working generation available and the pending update due for retry.

### Inspect and recover

```sh
flakelet check --machine darwin:my-mac --flake . web
sudo launchctl print system/org.nixos.flakelet-host
sudo tail -n 50 /var/log/flakelet-host.log
sudo flakelet status web --json
sudo flakelet boot
sudo flakelet host-sync
```

Use `boot` for local recovery only. `host-sync` can fetch changes.
Check `held`, `last_error`, `failed_units` and the service endpoint.
Correct the cause of a hold before using `sudo flakelet update web --force`.
Pin or disable a service if an automatic update would undo a manual rollback.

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

On a host without the module, arrange for `flakelet boot` to run after
the Nix store becomes available at startup.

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

To test the host module, build `checks.aarch64-darwin.host` and pass
its output to `python3 tests/darwin-host.py`. This test uses a disposable
host job, a real calendar tick and the existing unprivileged `_www`
account. It simulates a changed boot session with an unavailable source
and invalid evaluator. It does not reboot the Mac or change the host's users.
