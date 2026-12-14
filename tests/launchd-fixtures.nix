# Built as an ordinary user. The integration test keeps the outputs rooted
# for its entire lifetime and runs the CLI against a private host config.
{
  flake,
  name,
  port,
  dir,
}:
let
  pkgs = flake.inputs.nixpkgs.legacyPackages.aarch64-darwin;
  config = pkgs.writeText "launchd-test-config.json" (
    builtins.toJSON {
      nixpkgs = flake.inputs.nixpkgs.outPath;
      adios = flake.inputs.adios.outPath;
      flakelet_lib = "${flake.outPath}/lib";
      state_dir = "${dir}/state";
      runtime_dir = "${dir}/run";
      gcroot_dir = "${dir}/roots";
      providers_dir = "${dir}/providers";
    }
  );
  build =
    version:
    flake.lib.buildArtifact pkgs {
      inherit name;
      module = _: {
        impl = _: {
          launchd = {
            UserName = "_www";
            RunAtLoad = true;
            KeepAlive = true;
            ProgramArguments =
              if version == "crash" then
                [ "/usr/bin/false" ]
              else
                [
                  "${pkgs.python3}/bin/python3"
                  "${pkgs.writeText "server.py" ''
                    import http.server, os, pwd, time
                    assert os.getuid() == pwd.getpwnam("_www").pw_uid
                    time.sleep(${if version == "two" then "2" else "0"})
                    class Server(http.server.BaseHTTPRequestHandler):
                        def do_GET(self):
                            self.send_response(200)
                            self.end_headers()
                            self.wfile.write(b"${version}")
                    http.server.HTTPServer(("127.0.0.1", ${toString port}), Server).serve_forever()
                  ''}"
                ];
          };
          healthCheck = pkgs.writeShellScript "probe-${version}" ''
            set -eu
            test "$(/usr/bin/id -u)" = "$(/usr/bin/id -u _www)"
            ${if version == "timeout" then "exec /bin/sleep 15" else ""}
            body=$(${pkgs.curl}/bin/curl -fsS --noproxy '*' --retry 5 --retry-connrefused --retry-delay 1 http://127.0.0.1:${toString port}/)
            test "$body" = "${version}"
          '';
          exports = { inherit version; };
        };
      };
    };
  slow = build "timeout";
  one = build "one";
in
pkgs.linkFarm "launchd-fixtures" {
  inherit config one;
  metadata = pkgs.runCommand "job-new-revision" { } ''
    mkdir "$out"
    ln -s ${one}/{units,state.json,exports.json,health.json} "$out/"
    ${pkgs.jq}/bin/jq '.flake_rev = "docs-only"' ${one}/meta.json > "$out/meta.json"
  '';
  changedProbe = pkgs.runCommand "job-changed-probe" { } ''
    mkdir "$out"
    ln -s ${one}/{units,state.json,exports.json,meta.json} "$out/"
    ${pkgs.jq}/bin/jq '.argv = ["/usr/bin/false"]' ${one}/health.json > "$out/health.json"
  '';
  two = build "two";
  three = build "three";
  crash = build "crash";
  # Shorten the probe deadline for this deliberate failure.
  timeout = pkgs.runCommand "job-timeout" { } ''
    mkdir "$out"
    ln -s ${slow}/{units,meta.json,state.json,exports.json} "$out/"
    ${pkgs.jq}/bin/jq '.timeout_seconds = 1' ${slow}/health.json > "$out/health.json"
  '';
  invalid = pkgs.runCommand "job-wrong-platform" { } ''
    mkdir "$out"
    ln -s ${one}/{units,state.json,exports.json} "$out/"
    ${pkgs.jq}/bin/jq '.system = "x86_64-linux"' ${one}/meta.json > "$out/meta.json"
  '';
  foreign = pkgs.writeText "foreign.plist" (
    pkgs.lib.generators.toPlist { escape = true; } {
      Label = "cc.sebbe.flakelet.${name}";
      UserName = "_www";
      ProgramArguments = [
        "/bin/sleep"
        "300"
      ];
      RunAtLoad = true;
    }
  );
}
