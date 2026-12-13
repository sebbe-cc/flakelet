# Flakelet

This is the fleet fork of [Mic92/flakelet](https://github.com/Mic92/flakelet).
Target PRs at `sebbe-cc/flakelet:main`. Keep upstream history intact.
If the checkout lacks an upstream remote, run
`git remote add upstream https://github.com/Mic92/flakelet.git`.
Fetch both remotes with `git fetch --multiple origin upstream` and inspect
`git log --left-right upstream/main...origin/main`. Bring upstream changes
in on a review branch.

Linux uses systemd. Apple silicon uses the system launchd domain and a
root-controlled runtime directory. The nix-darwin module supplies the host
job, service configuration and evaluator account. See
[LaunchDaemons](docs/reference/launchd.md) for scheduling and recovery.
Transfers and purge are Linux-only. For off-machine checks, use a rendered
configuration with `--config`, `--machine NAME` for NixOS or
`--machine darwin:NAME` for nix-darwin.

Keep the Rust manager in `flakelet-core`, command parsing in `flakelet`,
service rendering in `lib/` and host integration in `modules/`.
Preserve existing Linux manifests, GC roots and rollback semantics.

## Checks

Use the PR's exact revision. Record the results on the PR. The fork uses
manual checks. Gradient serves Linux builds requested on gamedesk
(x86_64-linux) and homelab (aarch64-linux). The NixOS VM tests require a
KVM-capable builder. Run the Darwin check on an Apple silicon Mac.

```sh
nix flake check --no-build --all-systems
nix develop -c cargo test --workspace --locked
nix develop -c cargo clippy --workspace --locked --all-targets -- -D warnings

# gamedesk
nix build --no-link -L .#checks.x86_64-linux.{package,lib,vm,vm-transfer}

# homelab
nix build --no-link -L .#checks.aarch64-linux.{package,lib}

# Tempus. The CLI check also builds the package and runs the Rust tests.
nix build --no-link -L .#checks.aarch64-darwin.cli
out=$(nix build --no-link --print-out-paths .#checks.aarch64-darwin.launchd)
/usr/bin/plutil -lint "$out"/prebuilt/units/*.plist "$out"/runtime/units/*.plist "$out"/escaped.plist
host=$(nix build --no-link --print-out-paths .#checks.aarch64-darwin.host)
/usr/bin/plutil -lint "$host/host.plist"

# On an authorized test Mac with non-interactive sudo, run as a regular user.
python3 tests/launchd-lifecycle.py
python3 tests/darwin-host.py "$host"
```

To submit both Linux sets together through Gradient Build Requests, use

```sh
gradient build --project fleet --no-link 'checks.x86_64-linux.*,checks.aarch64-linux.package,checks.aarch64-linux.lib'
```

For a Mac release, follow [the release checks](docs/guides/darwin-release.md).
The VM gate changes the system profile and runs Nix garbage collection.
It requires a fresh, disposable guest. Never run it on a fleet host.

For Gradient integration see `/home/seb/repos/t3/infra/fleet-t3/skills/gradient-ci/SKILL.md`.

## Upgrades

Review `flake.lock` changes to nixpkgs, the nix-darwin test input and Adios separately from Rust
dependency updates in `Cargo.lock`. Run the checks above for each change.
Deployment tooling changes, dependency updates, upstream syncs and release
pins need Seb's review. Do not auto-merge them.

Merging to this fork does not deploy a host. Release a tested revision by
pinning its exact commit in a separate dotfiles PR. Host changes go through
Gradient and next-system. To roll back the runtime, restore the previous
pin through that same path. `flakelet rollback` changes an individual
service generation and leaves the runtime package in place.
