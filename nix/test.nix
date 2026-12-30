# Starts a machine with the module: the service, its configuration, its data, and nginx in front of it.
self:
{
  name = "cfbsidian";

  nodes.machine = { pkgs, ... }: {
    imports = [ self.nixosModules.default ];
    services.cfbsidian = {
      enable = true;
      domain = "notes.test";
      # There is no bucket, but the server must start without it.
      configFile = pkgs.writeText "config.toml" ''
        oidc_issuer = "https://auth.test"
        s3_endpoint = "https://s3.test"
        s3_bucket = "vault"
        s3_access_key_id = "id"
        s3_secret_access_key = "key"
        password = "password"
      '';
      nginx = true;
    };
    security.acme = {
      acceptTerms = true;
      defaults.email = "admin@notes.test";
    };
    networking.hosts."127.0.0.1" = [ "notes.test" ];
  };

  testScript = ''
    machine.wait_for_unit("cfbsidian.service")
    machine.wait_for_open_port(8080)
    machine.wait_for_open_port(443)
    assert machine.succeed("curl -fsk https://notes.test/healthz") == "ok"
    machine.succeed("curl -fsk https://notes.test/style.css | grep -q cf-button")
    assert "https://notes.test/mcp" in machine.succeed("curl -fsk https://notes.test/.well-known/oauth-protected-resource")
    machine.succeed("test -s /var/lib/cfbsidian/cfbsidian.db")
    machine.succeed("systemctl restart cfbsidian.service")
    machine.wait_for_open_port(8080)
    machine.succeed("systemctl is-active cfbsidian.service")
  '';
}
