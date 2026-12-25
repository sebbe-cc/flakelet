{
  description = "A loopback HTTP server packaged as a Flakelet LaunchDaemon";

  outputs = _: {
    flakelets.default =
      { types, promise, ... }:
      {
        options.port = {
          type = types.int;
          default = 8000;
        };
        result = promise (
          { options, inputs }:
          let
            inherit (inputs.nixpkgs) pkgs;
            port = toString options.port;
            root = pkgs.writeTextDir "index.html" "ready";
          in
          {
            launchd = {
              UserName = "nobody";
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
                "${root}"
              ];
            };
            healthCheck = pkgs.writeShellScript "check-web" ''
              exec ${pkgs.curl}/bin/curl -fsS --retry 5 --retry-connrefused \
                --retry-delay 1 http://127.0.0.1:${port}/ -o /dev/null
            '';
            exports.ports.http.port = options.port;
          }
        );
      };
  };
}
