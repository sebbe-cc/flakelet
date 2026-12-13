{
  lib,
  stdenv,
  rustPlatform,
  makeWrapper,
  nix,
  nix-eval-jobs,
  gnutar,
  zstd,
  getent,
  gitMinimal,
  openssh,
}:

rustPlatform.buildRustPackage {
  pname = "flakelet";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./flakelet
      ./flakelet-core
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ makeWrapper ];

  # Linux transfers need GNU tar, zstd and getent. systemctl and chown
  # come from the host. A host git/ssh still wins.
  postInstall = ''
    wrapProgram $out/bin/flakelet \
      --prefix PATH : ${
        lib.makeBinPath (
          [
            nix
            nix-eval-jobs
          ]
          ++ lib.optionals stdenv.hostPlatform.isLinux [
            gnutar
            zstd
            getent
          ]
        )
      } \
      --suffix PATH : ${
        lib.makeBinPath [
          gitMinimal
          openssh
        ]
      }
  '';

  meta = {
    description = "Runtime-managed systemd and launchd services from Nix flakes";
    license = lib.licenses.mit;
    mainProgram = "flakelet";
    platforms = lib.platforms.linux ++ [ "aarch64-darwin" ];
  };
}
