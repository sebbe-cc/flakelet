# Qualify a Flakelet revision for Apple silicon

Record the candidate SHA before starting. Use that same source and lock for
the Linux builds, the native CLI, and every nix-darwin configuration.
The test harness can come from a newer checkout when qualifying an earlier
runtime. Keep the two revisions distinct in the report.

## Support matrix

| Capability | Apple silicon macOS | Linux |
| --- | --- | --- |
| Target | `aarch64-darwin` | `x86_64-linux`, `aarch64-linux` |
| Service | One system LaunchDaemon per entry | systemd units, sockets, timers, paths and generators |
| Sources | Flake references and prebuilt artifacts | Flake references and prebuilt artifacts |
| Host integration | nix-darwin, `--machine darwin:NAME` | NixOS, `--machine NAME` |
| Scheduling | Minutely, hourly or daily with whole-minute offsets | systemd calendar expressions |
| Recovery | Probes, holds, rollback, GC roots and offline boot | Probes, holds, rollback, GC roots and offline boot |
| State transfer and purge | Unsupported | Export, import and purge |

User LaunchAgents and Intel Macs are outside the Darwin release gate.
The host remains responsible for accounts, secrets and persistent data.
See the [LaunchDaemon contract](../reference/launchd.md).

## Native checks

Start with the exact revision in a clean checkout. Run the package, library,
VM, transfer and native checks in [AGENTS.md](../../AGENTS.md). Use a Mac
with non-interactive sudo for the two opt-in Python tests. Run them from
the repository root as an ordinary user, with Python assertions enabled.

- `tests/launchd-lifecycle.py` exercises prebuilt services. It checks bad
  inputs, ownership conflicts, startup failures, timeouts, disabled jobs
  and recovery after killing its own updater.
- `tests/darwin-host.py` takes the store path of
  `checks.aarch64-darwin.host`. It changes only the version file of a
  local flake and waits for the real launchd calendar tick. Check that the
  served response and exports advance from one to two, the host system
  stays fixed, and a settings change switches the port exactly once.
  A failing probe must restore two and place the candidate on hold.
  The test then deploys three, prunes old generations and rolls back.

Both use unique jobs and loopback ports. Verify cleanup on failure before
rerunning. The simulated session change in the host test is useful during
development. A release additionally requires a powered-off guest boot.

## Disposable VM gate

Use an **empty Apple silicon macOS VM reserved for destruction** with Nix
installed independently of nix-darwin. The test activates five complete
nix-darwin systems, changes the host name and system profile, provisions
and retires `_flakelet` (UID and GID 847), and runs store-wide Nix garbage
collection. Start from a clean image for each attempt. Do not mount the
physical host's Nix store into the guest.

Build the guest systems on an Apple silicon Mac. Set `candidate` to an
absolute path to the candidate source. Run from the harness checkout.

```sh
name="release$(openssl rand -hex 6)"
systems=$(nix build --impure --out-link ./release-systems --print-out-paths \
  --expr "import ./tests/darwin-vm.nix {
    flake = builtins.getFlake \"$candidate\";
    name = \"$name\";
    port = 18273;
  }")
nix-store --export $(nix-store --query --requisites "$systems") > vm.nar
printf '%s\n' "$name" "$systems"
```

Transfer only the archive, the printed name and path, and
`tests/darwin-vm.py` to the guest. Keep the guest free of other roots
pointing to the test closure. In the guest, set `name` and `systems`
to the printed values, then run as root.

```sh
nix-store --import < vm.nar
"$systems/python/bin/python3" -I -u darwin-vm.py --disposable-vm "$name" "$systems"
```

Staging must report three different responses, collection of the oldest
artifact, then a rollback to two. The verifier installs a one-shot system
job for the next boot. It never issues a power command. Disable guest
auto-login and shut down the guest. Disconnect networking and shared
directories. Start the guest again without logging in. The VM console
must remain owned by root, with no user sessions and no default route.

Read `/var/log/<name>.log` from the guest disk after shutdown. Allow time
for service recovery and both cleanup switches before stopping the VM.
The verifier requires a new boot session, the previous version and exports,
and exactly one listener matching the system job's PID. It withdraws the
service while the host job is enabled, then switches the module off.
Require the final `PASS` line and verify there is no remaining service,
host plist, configuration link, test account or generation root.

Discard the guest even after a failure. Remove the export archive and
`release-systems` link from the build Mac. Record the SHA, OS and tool
versions, CI evaluation, observed versions, boot result and cleanup in
the release bead before a consumer pins the candidate.
