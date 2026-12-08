# The rust-overlay toolchains: rust-bin.* only exists with this overlay
# applied, which is every pkgs this flake touches.
{ inputs, ... }:
{
  perSystem =
    { system, ... }:
    {
      _module.args.pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ inputs.rust-overlay.overlays.default ];
      };
    };
}
