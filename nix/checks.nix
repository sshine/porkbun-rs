# Everything `nix flake check` runs: the two binaries, the wasm bundle, the
# chart, cargo tests and clippy, the config sync, and the browser suite.
{
  inputs,
  lib,
  ...
}:
{
  perSystem =
    { pkgs, self', ... }:
    let
      rust = import ./_rust.nix {
        inherit inputs lib pkgs;
      };
      inherit (rust)
        craneLib
        nativeArgs
        cargoArtifacts
        wasmArgs
        wasmDeps
        ;

      playwright = import ./_playwright.nix {
        inherit pkgs;
        withChromium = false;
      };

      # The build sandbox has no /etc/fonts, and Chromium crashes while
      # laying out the results table when every glyph falls back. A one-font
      # fontconfig is enough for the page.
      fontsConf = pkgs.makeFontsConf {
        fontDirectories = [ pkgs.dejavu_fonts ];
      };

      # Kubeconform normally downloads schemas from raw.githubusercontent.com,
      # which the Nix sandbox cannot reach. Pin the five schemas the chart
      # actually renders, from one commit of yannh/kubernetes-json-schema.
      schemaDir = pkgs.linkFarm "porkbun-rs-k8s-schemas" [
        {
          name = "configmap-v1.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/e62c03bd5a52fd34ff6ac28d083e2a300e0ae7c1/master-standalone-strict/configmap-v1.json";
            hash = "sha256-4qI/0kL9tRTHUNW8FEX06AuXsINS+JLIVu4dKjvhfkg=";
          };
        }
        {
          name = "deployment-apps-v1.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/e62c03bd5a52fd34ff6ac28d083e2a300e0ae7c1/master-standalone-strict/deployment-apps-v1.json";
            hash = "sha256-TvJPaKmTSibUFyoHoGb1ni58Jp1GVCU4o4zKE01GnfA=";
          };
        }
        {
          name = "persistentvolumeclaim-v1.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/e62c03bd5a52fd34ff6ac28d083e2a300e0ae7c1/master-standalone-strict/persistentvolumeclaim-v1.json";
            hash = "sha256-saFVPqb8GW8xuWIpaqKDamHuiVFv0uX8qyDfhEct160=";
          };
        }
        {
          name = "poddisruptionbudget-policy-v1.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/e62c03bd5a52fd34ff6ac28d083e2a300e0ae7c1/master-standalone-strict/poddisruptionbudget-policy-v1.json";
            hash = "sha256-EAC3UoL7c2uK5J6Mwm5sUi4cgNHhoMDSnqlfrFWvDoQ=";
          };
        }
        {
          name = "service-v1.json";
          path = pkgs.fetchurl {
            url = "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/e62c03bd5a52fd34ff6ac28d083e2a300e0ae7c1/master-standalone-strict/service-v1.json";
            hash = "sha256-wD8o+2Fgs4Ast1zDjWUJH53M68Upa/HaKPcbp7p8KIg=";
          };
        }
      ];

      e2e =
        pkgs.runCommand "porkbun-rs-e2e"
          {
            nativeBuildInputs = [
              playwright.playwright-test
              pkgs.nodejs
              pkgs.bash
            ];
            PLAYWRIGHT_BROWSERS_PATH = "${playwright.browsers}";
            PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
            FONTCONFIG_FILE = fontsConf;
            PORKBUN_WEB_BIN = "${self'.packages.porkbun-web}/bin/porkbun-web";
            PORKBUN_WEB_STATIC_ROOT = "${self'.packages.frontend}";
            PORKBUN_WEB_TLDS = "${../config/tlds.jsonl}";
            SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
            CI = "1";
          }
          ''
            cp -r ${../e2e} e2e
            chmod -R u+w e2e
            cd e2e
            export HOME=$TMPDIR
            playwright test -c playwright.config.ts
            touch $out
          '';

      chartRenders =
        pkgs.runCommand "porkbun-rs-chart-renders"
          {
            nativeBuildInputs = [
              pkgs.kubernetes-helm
              pkgs.kubeconform
              pkgs.yq-go
            ];
          }
          ''
            helm template porkbun-rs ${../deploy/helm/porkbun-rs} \
              --namespace porkbun-rs \
              --set apiKeys.existingSecret=porkbun-rs-api-keys \
              > rendered.yaml

            # The ConfigMap is generated from files/. Each list must equal the
            # file the Rust crate embeds, not merely parse.
            yq -r 'select(.kind == "ConfigMap") | .data."gtlds.txt"' rendered.yaml \
              > rendered-gtlds.txt
            yq -r 'select(.kind == "ConfigMap") | .data."tlds.jsonl"' rendered.yaml \
              > rendered-tlds.jsonl
            diff -u ${../config/gtlds.txt} rendered-gtlds.txt
            diff -u ${../config/tlds.jsonl} rendered-tlds.jsonl

            kubeconform -strict -summary \
              -schema-location '${schemaDir}/{{.ResourceKind}}{{.KindSuffix}}.json' \
              rendered.yaml
            touch $out
          '';

      configSync = pkgs.runCommand "porkbun-rs-config-sync" { } ''
        cmp ${../config/gtlds.txt} ${../deploy/helm/porkbun-rs/files/gtlds-full.txt}
        cmp ${../config/tlds.jsonl} ${../deploy/helm/porkbun-rs/files/gtlds-prices.jsonl}
        touch $out
      '';

      frontendBoots = pkgs.runCommand "porkbun-rs-frontend-boots" { } ''
        grep -q porkbun_frontend.js ${self'.packages.frontend}/index.html
        test -f ${self'.packages.frontend}/porkbun_frontend.js
        test -f ${self'.packages.frontend}/style.css
        touch $out
      '';

      porkbundCheck =
        pkgs.runCommand "porkbund-check-config"
          {
            nativeBuildInputs = [ self'.packages.porkbund ];
          }
          ''
            porkbund --check-config --gtlds=${../config/gtlds.txt}
            touch $out
          '';

      webCheck =
        pkgs.runCommand "porkbun-web-check-config"
          {
            nativeBuildInputs = [ self'.packages.porkbun-web ];
            SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
          }
          ''
            porkbun-web --check-config \
              --tlds=${../config/tlds.jsonl} \
              --static-root=${self'.packages.frontend} \
              --daemon-url=http://127.0.0.1:8080
            touch $out
          '';
    in
    {
      checks = {
        inherit (self'.packages)
          porkbund
          porkbun-web
          frontend
          chart
          ;

        cargo-test = craneLib.cargoTest (
          nativeArgs
          // {
            pname = "porkbun-rs-test";
            inherit cargoArtifacts;
          }
        );

        cargo-clippy = craneLib.cargoClippy (
          nativeArgs
          // {
            pname = "porkbun-rs-clippy";
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--all-targets -- -D warnings";
          }
        );

        cargo-clippy-wasm = craneLib.cargoClippy (
          wasmArgs
          // {
            pname = "porkbun-frontend-clippy";
            cargoArtifacts = wasmDeps;
            cargoClippyExtraArgs = "--package porkbun-frontend --target wasm32-unknown-unknown -- -D warnings";
          }
        );

        inherit
          e2e
          chartRenders
          configSync
          frontendBoots
          porkbundCheck
          webCheck
          ;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        image = self'.packages.image;
      };
    };
}
