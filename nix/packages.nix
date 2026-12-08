# The builds. crane rather than crate2nix: one crate compiles for wasm32
# only, and a cross target is the one thing crate2nix does not do cleanly.
{
  inputs,
  lib,
  ...
}:
{
  perSystem =
    { pkgs, ... }:
    let
      rust = import ./_rust.nix {
        inherit inputs lib pkgs;
      };
      inherit (rust)
        craneLib
        src
        version
        nativeArgs
        cargoArtifacts
        wasmArgs
        wasmDeps
        ;

      packageArgs =
        crate:
        rust.common
        // {
          cargoExtraArgs = "--locked --package ${crate}";
          inherit cargoArtifacts;
        };

      porkbund = craneLib.buildPackage (
        packageArgs "porkbund"
        // {
          pname = "porkbund";
          meta = {
            description = "Porkbun lookup daemon with a persisted, rate-limited queue";
            homepage = "https://github.com/sshine/porkbun-rs";
            mainProgram = "porkbund";
            license = with lib.licenses; [
              mit
              asl20
            ];
            platforms = lib.platforms.unix;
          };
        }
      );

      porkbun-web = craneLib.buildPackage (
        packageArgs "porkbun-web"
        // {
          pname = "porkbun-web";
          meta = {
            description = "Porkbun lookup web service and Leptos WASM bundle";
            homepage = "https://github.com/sshine/porkbun-rs";
            mainProgram = "porkbun-web";
            license = with lib.licenses; [
              mit
              asl20
            ];
            platforms = lib.platforms.unix;
          };
        }
      );

      # The CLI must match the crate pin exactly; wasm-bindgen refuses to run
      # against a wasm built by another point release. nixpkgs ships a
      # slightly older one, so this builds the pinned version from source.
      wasmBindgen = pkgs.buildWasmBindgenCli rec {
        version = "0.2.130";
        src = pkgs.fetchCrate {
          pname = "wasm-bindgen-cli";
          inherit version;
          hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
        };
        cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
          inherit src;
          pname = "wasm-bindgen-cli";
          inherit version;
          hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
        };
      };

      porkbun-frontend-wasm = craneLib.buildPackage (
        wasmArgs
        // {
          pname = "porkbun-frontend-wasm";
          cargoArtifacts = wasmDeps;
          doCheck = false;
          installPhase = ''
            runHook preInstall
            mkdir -p $out
            cp target/wasm32-unknown-unknown/release/porkbun-frontend.wasm $out/
            runHook postInstall
          '';
          meta = {
            description = "The Porkbun lookup frontend, compiled to wasm32";
            platforms = lib.platforms.unix;
          };
        }
      );

      # The browser-visible bundle: wasm-bindgen glue plus the static shell,
      # laid out as porkbun-web serves it.
      frontend = pkgs.stdenv.mkDerivation {
        pname = "porkbun-rs-frontend";
        inherit version;
        dontUnpack = true;
        nativeBuildInputs = [ wasmBindgen ];
        buildPhase = ''
          runHook preBuild
          mkdir -p $out
          # --out-name: index.html imports porkbun_frontend.js, and the crate's
          # binary is porkbun-frontend.wasm. The name is the contract between
          # the two builds.
          wasm-bindgen --target web --out-name porkbun_frontend \
            --out-dir $out ${porkbun-frontend-wasm}/porkbun-frontend.wasm
          cp ${../crates/porkbun-frontend/web}/*.* $out/
          runHook postBuild
        '';
        installPhase = "true";
        meta = {
          description = "The porkbun-rs frontend, as static files";
          platforms = lib.platforms.unix;
        };
      };

      chart =
        pkgs.runCommand "porkbun-rs-chart"
          {
            nativeBuildInputs = [ pkgs.kubernetes-helm ];
          }
          ''
            mkdir -p $out
            helm package ${../deploy/helm/porkbun-rs} --destination $out
          '';

      image = pkgs.callPackage ./_image.nix {
        inherit
          porkbund
          porkbun-web
          frontend
          version
          ;
      };
    in
    {
      packages = {
        default = porkbund;
        inherit
          porkbund
          porkbun-web
          frontend
          chart
          ;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        inherit image;
      };

      apps = {
        default = {
          type = "app";
          program = lib.getExe porkbund;
          meta.description = "Run the Porkbun lookup daemon";
        };
        porkbund = {
          type = "app";
          program = lib.getExe porkbund;
          meta.description = "Run the Porkbun lookup daemon";
        };
        porkbun-web = {
          type = "app";
          program = lib.getExe porkbun-web;
          meta.description = "Run the Porkbun lookup web service";
        };
      };
    };
}
