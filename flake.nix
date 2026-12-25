{
  description = "Runtime-managed systemd and launchd services from Nix flakes";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # Only the module check instantiates nix-darwin. Hosts bring their own.
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin/4b5cbe678066bd8b626d777441512c94a2c14c1e";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # llakala's fork, the one g3-code's modules use.
    adios = {
      url = "github:llakala/lladios";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      nix-darwin,
      adios,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      hostModule =
        platform:
        { pkgs, lib, ... }:
        {
          imports = [
            ./modules/common.nix
            platform
          ];
          services.flakelets = {
            package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.flakelet;
            nixpkgs = lib.mkDefault nixpkgs.outPath;
            adios = lib.mkDefault adios.outPath;
            flakeletLib = lib.mkDefault "${self}/lib";
          };
        };
    in
    {
      packages = forAllSystems (system: rec {
        flakelet = nixpkgs.legacyPackages.${system}.callPackage ./default.nix { };
        default = flakelet;
      });

      # Build a service artifact off-machine, for `services.<name>.prebuilt`
      # or `flakelet activate`: flakelet.lib.buildArtifact pkgs { name; module; settings; }
      lib.buildArtifact =
        pkgs:
        import ./lib/artifact.nix {
          inherit pkgs;
          adios = adios.outPath;
        };

      nixosModules = {
        flakelet = hostModule ./modules/nixos.nix;
        default = self.nixosModules.flakelet;
      };

      darwinModules = {
        flakelet = hostModule ./modules/darwin.nix;
        default = self.darwinModules.flakelet;
      };

      templates.default = {
        path = ./templates/service;
        description = "A flakelet service flake";
      };
      templates.launchd = {
        path = ./templates/launchd;
        description = "A system LaunchDaemon with a loopback HTTP health check";
      };

      devShells = forAllSystems (system: {
        default =
          let
            pkgs = nixpkgs.legacyPackages.${system};
          in
          pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              clippy
              rustfmt
              rust-analyzer
              nix-eval-jobs
            ];
          };
      });

      checks = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          package = self.packages.${system}.flakelet;
        in
        {
          inherit package;
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          lib = pkgs.callPackage ./tests/lib.nix { adios = adios.outPath; };
          vm = pkgs.testers.runNixOSTest (
            import ./tests/vm.nix {
              flakeletModule = self.nixosModules.flakelet;
              inherit (self.lib) buildArtifact;
            }
          );
          vm-transfer = pkgs.testers.runNixOSTest (
            import ./tests/vm-transfer.nix { flakeletModule = self.nixosModules.flakelet; }
          );
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          host = import ./tests/darwin-host.nix { inherit self pkgs nix-darwin; };
          launchd = pkgs.callPackage ./tests/launchd.nix { adios = adios.outPath; };
          cli = pkgs.runCommand "flakelet-darwin-cli" { nativeBuildInputs = [ package ]; } ''
            flakelet --help > help
            grep -F 'macOS manages system LaunchDaemons' help

            expect_error() {
              expected="$1"
              shift
              if flakelet "$@" 2>error; then
                echo "unexpected success: flakelet $*" >&2
                exit 1
              fi
              grep -F "$expected" error
            }

            # Off-machine commands can read a config and reach the evaluator.
            echo '{"adios":"${adios}","flakelet_lib":"${./lib}"}' > config.json
            expect_error 'no services with a flake reference' --config config.json driver
            expect_error 'no services with a flake reference' --config config.json check
            expect_error "service 'demo' is not configured" --config config.json build demo

            # Host commands require authority. Linux transfers are unsupported.
            expect_error 'requires root' --config config.json activate demo /nix/store/demo
            expect_error 'unavailable on macOS' --config missing.json import -
            expect_error 'unavailable on macOS' --config missing.json export demo --dry-run
            expect_error 'unavailable on macOS' --config missing.json remove demo --purge
            touch "$out"
          '';
        }
      );
    };
}
