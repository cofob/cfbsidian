self:
{ config, lib, pkgs, ... }:

let
  inherit (lib) mkEnableOption mkIf mkOption types;
  cfg = config.services.cfbsidian;
  address = "127.0.0.1:${toString cfg.port}";
in
{
  options.services.cfbsidian = {
    enable = mkEnableOption "cfbsidian, an MCP server for an Obsidian vault";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = "the package of this flake";
      description = "Package to use.";
    };

    domain = mkOption {
      type = types.str;
      example = "notes.example.com";
      description = "Domain of the site. It must have HTTPS.";
    };

    port = mkOption {
      type = types.port;
      default = 8080;
      description = "Local port for the HTTPS proxy.";
    };

    configFile = mkOption {
      type = types.path;
      example = "/run/agenix/cfbsidian.toml";
      description = ''
        The file from `cfbsidian setup`. It has the keys of the bucket, so only root must be able to read it.
      '';
    };

    environment = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = { CFBSIDIAN_READ_ONLY = "true"; };
      description = "Values that replace those of the file. Do not put secrets here.";
    };

    nginx = mkEnableOption "a virtual host in nginx with a certificate from ACME";
  };

  config = mkIf cfg.enable {
    systemd.services.cfbsidian = {
      description = "MCP server for an Obsidian vault";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      environment = {
        CFBSIDIAN_PUBLIC_URL = "https://${cfg.domain}";
        CFBSIDIAN_LISTEN = address;
        CFBSIDIAN_DATA_DIR = "%S/cfbsidian";
        CFBSIDIAN_CONFIG = "%d/config";
      }
      // cfg.environment;

      serviceConfig = {
        ExecStart = "${lib.getExe cfg.package} serve";
        Restart = "on-failure";
        DynamicUser = true;
        StateDirectory = "cfbsidian";
        StateDirectoryMode = "0700";
        LoadCredential = "config:${cfg.configFile}";

        CapabilityBoundingSet = "";
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        PrivateDevices = true;
        PrivateUsers = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectProc = "invisible";
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [ "@system-service" "~@privileged" ];
        UMask = "0077";
      };
    };

    services.nginx = mkIf cfg.nginx {
      enable = true;
      virtualHosts.${cfg.domain} = {
        enableACME = true;
        forceSSL = true;
        locations."/" = {
          proxyPass = "http://${address}";
          # Large files go through without a copy on the disk.
          extraConfig = ''
            proxy_set_header Host $host;
            proxy_http_version 1.1;
            proxy_buffering off;
            proxy_request_buffering off;
            client_max_body_size 51m;
          '';
        };
      };
    };
  };
}
