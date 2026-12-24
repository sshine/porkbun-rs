# porkbun-rs / domain-service

## Deploying

When asked to deploy (or deploy domains), deploy the container image, not
individual crates. Bump the patch version of the workspace package
(`[workspace.package].version` in `Cargo.toml`) unless explicitly told to bump
major/minor or a specific version; keep the `porkbun-*` pins in
`[workspace.dependencies]` and `deploy/helm/domain-service/Chart.yaml`
(`version` and `appVersion`) in step. Every crate inherits the workspace version.

Run `just ci`, then `just image-push` to build and push the image to
`cr.shine.town/sshine/domain-service` (tags `:latest`, the version, and the short
sha; skopeo auth comes from the containers auth file). CI is stripped and builds
nothing. Commit and push to GitHub. Update the pinned image tag in
kubenix-cluster `apps/domains.nix` and deploy it if the chart or tag changed.
