{
  description = "cfbsidian: MCP server for an Obsidian vault";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay, ... }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ];
      eachSystem = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      }));
    in
    {
      packages = eachSystem (pkgs: { default = pkgs.callPackage ./nix/package.nix { }; });

      nixosModules.default = import ./nix/module.nix self;

      checks = eachSystem (pkgs:
        { package = self.packages.${pkgs.stdenv.hostPlatform.system}.default; }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          module = pkgs.testers.runNixOSTest (import ./nix/test.nix self);
        });

      devShells = eachSystem (pkgs: {
        default = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.stable.latest.default.override {
              targets = [ "x86_64-unknown-linux-musl" "aarch64-unknown-linux-musl" ];
            })
            pkgs.cargo-zigbuild
            pkgs.zig
            pkgs.rclone
          ];
        };
      });
    };
}
