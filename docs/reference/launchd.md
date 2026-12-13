# LaunchDaemon artifacts

For `aarch64-darwin`, a [service module](service-module.md) returns one
system-wide LaunchDaemon. The host still selects `flakelets.<attr>` and
supplies settings. A shared module can branch in `impl` on
`inputs.nixpkgs.pkgs.stdenv.hostPlatform.isDarwin`.

This describes artifact generation only. Building an artifact leaves
launchd untouched.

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
  enforce a 60-second timeout. Exit zero signals readiness.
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

A consumer must validate the target, label, job, identity and probe
before making any change, including when it loads a prebuilt artifact.

## Try the example

The [loopback HTTP example](../../templates/launchd/flake.nix) includes
a probe and a port export. On an Apple silicon Mac, run the check from
the repository root and lint the generated files with Apple's parser.

```sh
out=$(nix build --no-link --print-out-paths .#checks.aarch64-darwin.launchd)
/usr/bin/plutil -lint "$out"/prebuilt/units/*.plist "$out"/runtime/units/*.plist "$out"/escaped.plist
```
