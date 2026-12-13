# darwin-host.py stages this as flake.nix next to a mutable version file.
{
  outputs = _: {
    flakelets.default =
      { types, ... }:
      {
        options.port.type = types.int;
        impl =
          { options, inputs }:
          let
            inherit (inputs.nixpkgs) pkgs;
            version = builtins.readFile ./version;
            page = pkgs.writeTextDir "index.html" version;
            port = toString options.port;
          in
          {
            launchd = {
              UserName = "_www";
              RunAtLoad = true;
              KeepAlive = true;
              ProgramArguments = [
                "${pkgs.python3}/bin/python3"
                "-m"
                "http.server"
                port
                "--bind"
                "127.0.0.1"
                "--directory"
                "${page}"
              ];
            };
            # A real listener with a deliberately failing readiness check.
            healthCheck = pkgs.writeShellScript "release-probe" ''
              set -eu
              body=$(${pkgs.curl}/bin/curl -fsS --noproxy '*' --retry 5 --retry-connrefused \
                --retry-delay 1 http://127.0.0.1:${port}/)
              test "$body" = ${pkgs.lib.escapeShellArg version}
              test "$body" != broken
            '';
            exports = {
              inherit version;
              ports.http.port = options.port;
            };
          };
      };
  };
}
