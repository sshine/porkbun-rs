# Credentials for the daemon and the live API tests.
#
# secretspec.toml declares which secrets are needed; where the values come from
# is each developer's choice (system keyring locally, workflow environment in
# CI). Nothing secret is committed.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      devshells.default.packages = [ pkgs.secretspec ];
    };
}
