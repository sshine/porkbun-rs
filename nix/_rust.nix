# The Rust inputs shared by the packages and the checks.
#
# Underscore-prefixed so import-tree leaves it as a plain helper rather than
# a flake module.
{
  inputs,
  lib,
  pkgs,
}:
let
  # The toolchain from rust-toolchain.toml, which names wasm32 as a target:
  # one toolchain for both builds.
  toolchain = pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;

  craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

  # Cargo files plus the config the core crate embeds with include_str!. The
  # frontend's static shell is copied directly from the tree, so it does not
  # need to be in this source filter.
  src = lib.cleanSourceWith {
    src = ../.;
    filter = path: type: craneLib.filterCargoSources path type || lib.hasInfix "/config/" path;
  };

  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  # aws-lc-sys (through reqwest's rustls) builds with cmake, and its x86
  # assembly path wants nasm.
  nativeBuildInputs = [
    pkgs.cmake
    pkgs.perl
  ]
  ++ lib.optionals pkgs.stdenv.hostPlatform.isx86_64 [ pkgs.nasm ];

  common = {
    inherit
      src
      version
      nativeBuildInputs
      ;
    strictDeps = true;
    # reqwest reads the CA store when a client is constructed. The Nix build
    # sandbox has no /etc/ssl/certs, so the test's client builder would fail
    # before it ever made a request.
    preCheck = ''
      export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
    '';
  };

  nativeArgs = common // {
    cargoExtraArgs = "--locked --workspace --exclude domain-service-frontend";
  };

  cargoArtifacts = craneLib.buildDepsOnly (
    nativeArgs
    // {
      pname = "domain-service-deps";
    }
  );

  wasmArgs = common // {
    CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
    cargoExtraArgs = "--locked --package domain-service-frontend";
  };

  wasmDeps = craneLib.buildDepsOnly (
    wasmArgs
    // {
      pname = "domain-service-frontend-deps";
    }
  );
in
{
  inherit
    toolchain
    craneLib
    src
    version
    common
    nativeArgs
    cargoArtifacts
    wasmArgs
    wasmDeps
    ;
}
