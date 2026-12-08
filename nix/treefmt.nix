{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];
  perSystem =
    { pkgs, lib, ... }:
    let
      rust-toolchain = pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;
    in
    {
      treefmt = {
        projectRootFile = "flake.nix";

        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          # The toolchain's own rustfmt, not nixpkgs': the formatter and the
          # compiler must agree about edition 2024 syntax.
          package = rust-toolchain;
        };
        programs.taplo.enable = true;
        programs.mdformat.enable = true;
        programs.yamlfmt = {
          enable = true;
          settings.formatter.retain_line_breaks_single = true;
        };

        programs.prettier.enable = true;
        settings.formatter.prettier.includes = lib.mkForce [
          "*.css"
          "*.js"
          "*.json"
          "*.mjs"
          "*.ts"
        ];

        settings.global.excludes = [
          "target/**"
          "result"
          "result-*"
          "*.lock"
          "dist/**"
          # Helm templates are YAML with Go template directives interleaved,
          # which no YAML formatter can parse.
          "deploy/helm/*/templates/*"
          # Playwright writes these.
          "e2e/test-results/**"
          "e2e/playwright-report/**"
        ];
      };
    };
}
