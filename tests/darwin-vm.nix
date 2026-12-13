# Build on Apple silicon. Activate only inside a dedicated, disposable macOS VM.
{
  flake,
  name,
  port,
}:
let
  pkgs = flake.inputs.nixpkgs.legacyPackages.aarch64-darwin;
  artifacts = import ./launchd-fixtures.nix {
    inherit flake name port;
    dir = "/var/lib/flakelet";
  };
  system =
    version:
    (flake.inputs.nix-darwin.lib.darwinSystem {
      modules = [
        flake.darwinModules.default
        {
          system.stateVersion = 6;
          networking.hostName = "flakelet-qa";
          nixpkgs.hostPlatform = "aarch64-darwin";
          # Keep the VM's Nix installation independent of the test systems.
          nix.enable = false;
          # nix-darwin only retires managed IDs above 501. Reserve these
          # free IDs in the guest and explicitly retire them on the last switch.
          users.knownUsers = pkgs.lib.optional (version == "off") "_flakelet";
          users.knownGroups = pkgs.lib.optional (version == "off") "_flakelet";
          services.flakelets = {
            enable = version != "off";
            darwin = {
              uid = 847;
              gid = 847;
            };
            services = pkgs.lib.optionalAttrs (builtins.hasAttr version artifacts.entries) {
              ${name}.prebuilt = artifacts.entries.${version};
            };
          };
        }
      ];
    }).system;
in
assert builtins.match "release[a-f0-9]{12}" name != null;
pkgs.linkFarm "flakelet-release-vm" (
  pkgs.lib.genAttrs [ "one" "two" "three" "withdraw" "off" ] system // { python = pkgs.python3; }
)
