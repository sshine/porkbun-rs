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
        version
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

      domaind = craneLib.buildPackage (
        packageArgs "domaind"
        // {
          pname = "domaind";
          meta = {
            description = "domain-service daemon with a persisted, rate-limited queue";
            homepage = "https://github.com/sshine/porkbun-rs";
            mainProgram = "domaind";
            license = with lib.licenses; [
              mit
              asl20
            ];
            platforms = lib.platforms.unix;
          };
        }
      );

      domain-service = craneLib.buildPackage (
        packageArgs "domain-service"
        // {
          pname = "domain-service";
          meta = {
            description = "domain-service web service and Leptos WASM bundle";
            homepage = "https://github.com/sshine/porkbun-rs";
            mainProgram = "domain-service";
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

      domain-service-frontend-wasm = craneLib.buildPackage (
        wasmArgs
        // {
          pname = "domain-service-frontend-wasm";
          cargoArtifacts = wasmDeps;
          doCheck = false;
          installPhase = ''
            runHook preInstall
            mkdir -p $out
            cp target/wasm32-unknown-unknown/release/domain-service-frontend.wasm $out/
            runHook postInstall
          '';
          meta = {
            description = "domain-service frontend, compiled to wasm32";
            platforms = lib.platforms.unix;
          };
        }
      );

      # The browser-visible bundle: wasm-bindgen glue plus the static shell,
      # laid out as domain-service serves it.
      frontend = pkgs.stdenv.mkDerivation {
        pname = "domain-service-frontend";
        inherit version;
        dontUnpack = true;
        nativeBuildInputs = [ wasmBindgen ];
        buildPhase = ''
          runHook preBuild
          mkdir -p $out
          # --out-name: index.html imports domain_service_frontend.js, and the crate's
          # binary is domain-service-frontend.wasm. The name is the contract between
          # the two builds.
          wasm-bindgen --target web --out-name domain_service_frontend \
            --out-dir $out ${domain-service-frontend-wasm}/domain-service-frontend.wasm
          cp ${../crates/domain-service-frontend/web}/*.* $out/
          runHook postBuild
        '';
        installPhase = "true";
        meta = {
          description = "The domain-service frontend, as static files";
          platforms = lib.platforms.unix;
        };
      };

      chart =
        pkgs.runCommand "domain-service-chart"
          {
            nativeBuildInputs = [ pkgs.kubernetes-helm ];
          }
          ''
            mkdir -p $out
            helm package ${../deploy/helm/domain-service} --destination $out
          '';

      image = pkgs.callPackage ./_image.nix {
        inherit
          domaind
          domain-service
          frontend
          version
          ;
      };
    in
    {
      packages = {
        default = domaind;
        inherit
          domaind
          domain-service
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
          program = lib.getExe domaind;
          meta.description = "Run the domain-service daemon";
        };
        domaind = {
          type = "app";
          program = lib.getExe domaind;
          meta.description = "Run the domain-service daemon";
        };
        domain-service = {
          type = "app";
          program = lib.getExe domain-service;
          meta.description = "Run the domain-service web service";
        };
      };
    };
}
