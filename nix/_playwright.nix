# Playwright for the e2e suite, wired straight from nixpkgs.
#
# nixpkgs' playwright-test wrapper references the full browser set (Chromium,
# Firefox and WebKit); retargeting it at a trimmed set keeps the default
# devshell near 600 MB instead of 2.3 GB. The suite is headless Chromium, so
# chromium_headless_shell is all it needs.
#
# Underscore-prefixed so import-tree does not load it as a flake module;
# nix/devshell.nix and nix/checks.nix import it.
{ pkgs, withChromium }:
let
  browsers = pkgs.playwright-driver.browsers.override {
    inherit withChromium;
    withFirefox = false;
    withWebkit = false;
  };

  playwright-test = pkgs.playwright-test.overrideAttrs (old: {
    installPhase =
      builtins.replaceStrings [ "${pkgs.playwright-driver.browsers}" ] [ "${browsers}" ]
        old.installPhase;
  });
in
{
  inherit browsers playwright-test;
}
