# Git hooks via hk-nix. The generated hk.pkl is symlinked into the repo root
# by the devshell startup hook; hk.pkl is gitignored.
{ inputs, ... }:
{
  imports = [ inputs.hk-nix.flakeModules.default ];
  perSystem =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    let
      # By absolute store path: the `nix flake check` hk-check sandbox runs
      # hooks without the devshell PATH, so a bare `treefmt` is not found.
      treefmt = lib.getExe config.treefmt.build.wrapper;
    in
    {
      hk-nix.settings.hooks = {
        "pre-commit" = {
          fix = true;
          stash = "git";
          steps.treefmt = {
            check = "${treefmt} --fail-on-change --no-cache {{files}}";
            fix = "${treefmt} {{files}}";
          };
        };

        "pre-push".steps = {
          deadnix = {
            glob = "*.nix";
            check = "${lib.getExe pkgs.deadnix} --fail {{files}}";
          };

          # Two clippy passes, one per target: the host-side workspace, and
          # the one crate that compiles for the browser.
          clippy-native.check = "cargo clippy --workspace --exclude domain-service-frontend --all-targets -- -D warnings";
          clippy-wasm.check = "cargo clippy --package domain-service-frontend --target wasm32-unknown-unknown -- -D warnings";
          lock-check.check = "cargo metadata --locked --format-version 1 > /dev/null";
        };

        "commit-msg".steps.conventional.builtin = config.hk-nix.builtins.check_conventional_commit;
      };
    };
}
