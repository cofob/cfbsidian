{ lib, rustPlatform }:

let
  inherit (lib) fileset;
  version = (lib.importTOML ../Cargo.toml).package.version;
in
rustPlatform.buildRustPackage {
  pname = "cfbsidian";
  inherit version;
  src = fileset.toSource {
    root = ../.;
    fileset = fileset.unions [ ../Cargo.toml ../Cargo.lock ../assets ../migrations ../src ];
  };
  cargoLock.lockFile = ../Cargo.lock;
  # The hook for Cargo asks for the SQLite of nixpkgs. All other builds have the bundled one.
  preBuild = "export LIBSQLITE3_SYS_USE_PKG_CONFIG=0";
  # The CI runs the tests.
  doCheck = false;

  meta = {
    description = "MCP server for an Obsidian vault in an encrypted bucket of Remotely Save";
    homepage = "https://github.com/cofob/cfbsidian";
    mainProgram = "cfbsidian";
  };
}
