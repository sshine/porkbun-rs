# The development shell: everything `just` reaches for, and the environment
# the recipes assume. One shell for the whole workspace — the wasm target is
# in the toolchain file, not a separate shell.
{ inputs, ... }:
{
  imports = [ inputs.devshell.flakeModule ];
  perSystem =
    { config, pkgs, ... }:
    let
      playwright = import ./_playwright.nix {
        inherit pkgs;
        withChromium = false;
      };
    in
    {
      devshells.default = {
        packages = [
          (pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml)
          config.treefmt.build.wrapper
          config.hk-nix.package
          pkgs.deadnix
          # buildRustPackage gets this from stdenv; a bare `cargo build` here
          # needs a linker named on PATH.
          pkgs.stdenv.cc
          pkgs.cmake
          pkgs.perl
          pkgs.git
          pkgs.just

          # `just run-daemon` and `just live-test`.
          pkgs.secretspec

          # Chart rendering, cluster inspection, and the GitHub repo.
          pkgs.kubernetes-helm
          pkgs.kubectl
          pkgs.gh
          pkgs.yq-go
          pkgs.kubeconform
          pkgs.skopeo

          # The e2e fixture and the Playwright runner. Browsers come from the
          # store; there is no runtime download.
          pkgs.nodejs
          playwright.playwright-test
        ];

        env = [
          {
            name = "RUST_BACKTRACE";
            value = "1";
          }
          {
            name = "SSL_CERT_FILE";
            value = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
          }
          {
            name = "PLAYWRIGHT_BROWSERS_PATH";
            value = "${playwright.browsers}";
          }
          {
            name = "PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS";
            value = "true";
          }
        ];

        devshell.motd = "";
        devshell.startup.hk.text = config.hk-nix.shellHook;
      };
    };
}
