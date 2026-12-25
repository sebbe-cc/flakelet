# End-to-end test: a declarative flakelet service is evaluated, built and
# started at runtime inside the VM, without network access.
{ flakeletModule, buildArtifact }:
{ pkgs, lib, ... }:
let
  testService = pkgs.writeTextDir "flake.nix" ''
    {
      outputs = _: {
        flakelets.default =
          { types, ... }:
          {
            options = {
              greeting = { type = types.string; };
              port = {
                type = types.number;
                default = 8080;
                description = "export-only demo port";
              };
              offsets = { type = types.listOf types.number; default = [ ]; };
            };
            impl =
              { options, inputs }:
              let
                inherit (inputs.nixpkgs) pkgs;
                inherit (inputs.flakelet) name;
              in
              {
                services.''${name} = {
                  description = "flakelet test service";
                  wantedBy = [ "multi-user.target" ];
                  environment.GREETING = options.greeting;
                  serviceConfig.ExecStart = "''${pkgs.coreutils}/bin/sleep infinity";
                };
                # On-demand oneshot (no [Install]), like a timer's job.
                services.job.serviceConfig = {
                  Type = "oneshot";
                  ExecStart = "''${pkgs.bash}/bin/sh -c 'test ! -e /tmp/failjob'";
                };
                exports = {
                  metrics = [ { port = 9100; } ];
                  ports.web.port = options.port;
                };
              };
          };
      };
    }
  '';
  # A prebuilt service artifact, as CI would produce it: no runtime evaluation.
  prebuiltArtifact =
    name:
    {
      flakeRev ? "",
      description ? "prebuilt flakelet service ${name}",
    }:
    buildArtifact pkgs {
      inherit name flakeRev;
      module =
        { ... }:
        {
          impl =
            { inputs, ... }:
            let
              inherit (inputs.nixpkgs) pkgs;
              inherit (inputs.flakelet) name;
            in
            {
              services.${name} = {
                inherit description;
                wantedBy = [ "multi-user.target" ];
                serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
              };
              sockets."echo@" = {
                wantedBy = [ "sockets.target" ];
                instances = [
                  "1"
                  "2"
                ];
                socketConfig.ListenStream = "/run/${name}-echo/%i.sock";
                socketConfig.Accept = false;
              };
              services."echo@" = {
                restartIfChanged = false;
                serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
              };
              # A generator decides at daemon-reload how many instances exist.
              generators.echo = pkgs.writeShellScript "gen" ''
                mkdir -p "$1/sockets.target.wants"
                ln -s /run/systemd/system/${name}-echo@.socket "$1/sockets.target.wants/${name}-echo@3.socket"
              '';
            };
        };
    };
  # A service without units that only extends the host.
  toolsArtifact = toolsWith "tools-scratch";
  toolsArtifact2 = toolsWith "tools-scratch2";
  toolsWith =
    scratch:
    buildArtifact pkgs {
      name = "tools";
      module =
        { promise, ... }:
        {
          result = promise (
            { inputs }:
            {
              packages = [ inputs.nixpkgs.pkgs.hello ];
              dropins.tmpfiles = "d /var/lib/${scratch} 0750 nobody nogroup -";
              dropins.polkit = ''
                polkit.addRule(function(action, subject) {
                  if (action.id == "org.freedesktop.systemd1.manage-units" &&
                      subject.user == "alice" &&
                      action.lookup("unit") == "web-job.service") {
                    return polkit.Result.YES;
                  }
                });
              '';
            }
          );
        };
    };
  cliArtifact = prebuiltArtifact "cli" { };
  cliMetadata = prebuiltArtifact "cli" { flakeRev = "docs-only"; };
  cliArtifact2 = prebuiltArtifact "cli" { description = "changed cli unit"; };
  brokenArtifact = pkgs.linkFarm "flakelet-cli-broken" {
    "units/cli.service" = pkgs.writeText "cli.service" ''
      [Service]
      Type=exec
      ExecStart=/nonexistent
      [Install]
      WantedBy=multi-user.target
    '';
  };
in
{
  name = "flakelet";

  nodes.machine =
    { config, options, ... }:
    {
      imports = [ flakeletModule ];

      services.flakelets = {
        enable = true;
        services.web = {
          flake = "path:${testService}";
          settings = {
            greeting = "hello";
            port = 8080;
            offsets = [ (-1) ];
          };
        };
        services.static.prebuilt = prebuiltArtifact "static" { };
      };

      users.users.alice.isNormalUser = true;
      security.polkit.enable = true;

      nix.settings = {
        experimental-features = [
          "nix-command"
          "flakes"
        ];
        substituters = lib.mkForce [ ];
      };

      virtualisation = {
        writableStore = true;
        # Runtime-built generations must survive the reboot below.
        writableStoreUseTmpfs = false;
        additionalPaths = [
          config.services.flakelets.nixpkgs
          testService
          # Build-time closure of the runtime-built units (writeText/linkFarm),
          # so the offline VM does not fall back to a source bootstrap.
          pkgs.stdenvNoCC
          pkgs.bash
          pkgs.coreutils
          toolsArtifact
          toolsArtifact2
          cliArtifact
          cliMetadata
          cliArtifact2
          brokenArtifact
        ];
        memorySize = 4096;
        cores = 4;
      }
      # virtiofs instead of 9p for the host store is far faster but not yet
      # in upstream nixpkgs.
      // lib.optionalAttrs (options.virtualisation ? virtiofs) { virtiofs.enable = true; };
    };

  testScript = ''
    machine.wait_for_unit("multi-user.target")

    # The update oneshot evaluates and builds the service at runtime; `start`
    # blocks until it finished and fails loudly if it failed.
    machine.succeed("systemctl start flakelet-web.service", timeout=600)
    print(machine.execute("journalctl -u flakelet-web.service")[1])
    machine.succeed("systemctl is-active web.service")

    # Settings reached the unit, generation and state exist.
    machine.succeed("systemctl show web.service -p Environment | grep -q GREETING=hello")
    machine.succeed("test -f /nix/var/nix/gcroots/flakelet/web/gen-1/manifest.json")
    machine.succeed("flakelet status | grep -q '^web'")
    # Deployed at boot by flakelet-web.service.
    by = machine.succeed("flakelet status --json web | ${pkgs.jq}/bin/jq -c '.[0].changed.by'")
    assert '"kind":"unit"' in by and "flakelet-web.service" in by, by

    # Exports of the active generation are published for external consumers.
    machine.succeed("grep -q '\"port\": 8080' /run/flakelet/exports/web.json")

    # A prebuilt artifact is activated without any evaluation.
    machine.succeed("systemctl start flakelet-static.service", timeout=120)
    machine.succeed("systemctl is-active static.service")
    # Template instances are enabled and started. The service instance is
    # socket-activated from the shared template file.
    machine.succeed("systemctl is-active static-echo@1.socket static-echo@2.socket")
    machine.succeed("${pkgs.socat}/bin/socat -u /dev/null UNIX-CONNECT:/run/static-echo/2.sock")
    machine.wait_until_succeeds("systemctl is-active static-echo@2.service", timeout=30)
    machine.succeed("systemctl is-active static-echo@3.socket")

    # Imperative activation of a prebuilt artifact via the CLI.
    machine.succeed("flakelet activate cli ${cliArtifact}")
    machine.succeed("systemctl is-active cli.service")
    machine.succeed("flakelet status --json | grep -q 'prebuilt:cli'")

    # A service without units extends the host: its package is on PATH in a
    # fresh login, its directory exists and its polkit rule is in force.
    machine.fail("su - alice -c 'systemctl start web-job.service'")
    machine.succeed("flakelet activate tools ${toolsArtifact}")
    machine.succeed("su - alice -c hello | grep -q 'Hello, world'")
    machine.succeed('test "$(stat -c %U:%a /var/lib/tools-scratch)" = nobody:750')
    machine.wait_until_succeeds("su - alice -c 'systemctl start web-job.service'", timeout=30)
    # Disabling takes all of it back, enabling restores it.
    machine.succeed("flakelet disable tools")
    machine.fail("su - alice -c hello")
    machine.succeed("! test -e /run/tmpfiles.d/tools.conf && ! test -e /run/polkit-1/rules.d/tools.rules")
    machine.succeed("flakelet enable tools")
    machine.succeed("su - alice -c hello")
    # A changed drop-in is a new generation, and rolls back like one.
    machine.succeed("flakelet activate tools ${toolsArtifact2} | grep -q 'generation 2'")
    machine.succeed("test -d /var/lib/tools-scratch2 && su - alice -c hello")
    machine.succeed("su - alice -c 'systemctl start web-job.service'")
    machine.succeed("flakelet rollback tools | grep -q 'generation 1'")
    machine.succeed("grep -q 'tools-scratch ' /run/tmpfiles.d/tools.conf && su - alice -c hello")

    # A broken artifact is rolled back, leaves no generation behind and is
    # held instead of retried.
    machine.fail("flakelet activate cli ${brokenArtifact}")
    machine.succeed("systemctl is-active cli.service")
    machine.succeed("test \"$(ls /nix/var/nix/gcroots/flakelet/cli)\" = gen-1")
    assert "held" in machine.fail("flakelet activate cli ${brokenArtifact}")
    # A new revision with identical service, socket and generator paths
    # records its own manifest while both processes keep running.
    machine.succeed("${pkgs.socat}/bin/socat -u /dev/null UNIX-CONNECT:/run/cli-echo/1.sock")
    machine.wait_until_succeeds("systemctl is-active cli-echo@1.service", timeout=30)
    pid = machine.succeed("systemctl show -P MainPID cli-echo@1.service").strip()
    main = machine.succeed("systemctl show -P MainPID cli.service").strip()
    machine.succeed("flakelet activate cli ${cliMetadata} | grep -q 'generation 2'")
    machine.succeed("grep -q docs-only /nix/var/nix/gcroots/flakelet/cli/gen-2/manifest.json")
    assert pid == machine.succeed("systemctl show -P MainPID cli-echo@1.service").strip()
    assert main == machine.succeed("systemctl show -P MainPID cli.service").strip()
    # A changed unit still restarts the main service. The running agent
    # instance has restartIfChanged=false and survives the switch.
    machine.succeed("flakelet activate cli ${cliArtifact2} | grep -q 'generation 3'")
    assert pid == machine.succeed("systemctl show -P MainPID cli-echo@1.service").strip()
    assert main != machine.succeed("systemctl show -P MainPID cli.service").strip()
    # The kept socket must still listen once its service exits.
    machine.succeed("systemctl stop cli-echo@1.service")
    machine.succeed("${pkgs.socat}/bin/socat -u /dev/null UNIX-CONNECT:/run/cli-echo/1.sock")
    # A socket that lost its fd in an earlier reload (file unlinked at the
    # time) stays "active" but dead. With its service running the switch
    # would keep both, so it has to notice and restart them instead.
    machine.succeed(
        "f=$(readlink /run/systemd/system/cli-echo@.socket) && rm /run/systemd/system/cli-echo@.socket"
        " && systemctl daemon-reload && ln -s $f /run/systemd/system/cli-echo@.socket && systemctl daemon-reload"
    )
    machine.fail("${pkgs.socat}/bin/socat -u /dev/null UNIX-CONNECT:/run/cli-echo/3.sock")
    machine.succeed("systemctl start cli-echo@3.service")
    machine.succeed("flakelet activate cli ${cliArtifact} | grep -q 'generation 4'")
    machine.succeed("${pkgs.socat}/bin/socat -u /dev/null UNIX-CONNECT:/run/cli-echo/3.sock")
    machine.succeed("flakelet rollback cli | grep -q 'generation 3'")
    by = machine.succeed("flakelet status --json cli | ${pkgs.jq}/bin/jq -c '.[0].changed'")
    assert '"generation":3' in by and '"kind":"rollback","from":4' in by, by
    machine.succeed("systemctl is-active cli-echo@3.socket")
    machine.succeed("systemctl is-active cli.service")
    # lock pins what is deployed, not what upstream resolves to.
    machine.succeed("flakelet lock cli | grep -q 'prebuilt:cli'")
    machine.succeed("flakelet unlock cli")
    # A forced update still performs activation even with the same payload.
    main = machine.succeed("systemctl show -P MainPID cli.service").strip()
    machine.succeed("flakelet update cli --force")
    assert main != machine.succeed("systemctl show -P MainPID cli.service").strip()

    # A stale failure of an on-demand unit must not fail the next deploy.
    machine.succeed("touch /tmp/failjob")
    machine.fail("systemctl start web-job.service")
    machine.succeed("systemctl is-failed web-job.service && rm /tmp/failjob")
    machine.succeed("""echo '{"kind":"external","agent":"ci","id":"j1","caller":"me"}' > /tmp/by.json""")
    machine.succeed("flakelet update web --force --no-refresh --by-file /tmp/by.json | grep -q 'updated to generation'", timeout=600)
    by = machine.succeed("flakelet status --json web | ${pkgs.jq}/bin/jq -c '.[0].changed.by'")
    assert by.strip() == '{"kind":"external","agent":"ci","id":"j1","caller":"me"}', by

    # Reconcile keeps still-declared and imperative services.
    machine.succeed("flakelet reconcile")
    machine.succeed("systemctl is-active web.service static.service cli.service")

    # Off-machine style check: evaluate and build without touching state,
    # rooting the results for a later deploy step.
    # The directory must be reachable by the unprivileged eval user.
    machine.succeed("flakelet check --build --no-refresh --gc-roots-dir /tmp/roots | grep -q '^web: built /nix/store/'")
    machine.succeed("test -L /tmp/roots/web")
    machine.succeed("flakelet build web --no-refresh --out-link /tmp/out && test -L /tmp/out/web")
    machine.fail("flakelet check nosuchservice --no-refresh")

    # Boot relink restores a lost unit link.
    machine.succeed("rm /run/systemd/system/web.service")
    machine.succeed("flakelet boot")
    machine.succeed("test -L /run/systemd/system/web.service")

    # After a reboot the services come up from the boot relink alone.
    machine.shutdown()
    machine.start()
    machine.wait_for_unit("web.service")
    machine.wait_for_unit("cli.service")
    # /run is empty after a reboot, the relink restores what services added.
    machine.succeed("su - alice -c hello")
    machine.succeed("test -L /run/tmpfiles.d/tools.conf")
  '';
}
