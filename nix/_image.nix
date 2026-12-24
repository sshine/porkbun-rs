# The OCI image, built from the same derivations `nix flake check` verifies.
#
# streamLayeredImage rather than buildLayeredImage: it produces a script that
# writes the tarball to stdout, so CI never materialises a few hundred
# megabytes in the store. Pipe it into `skopeo copy docker-archive:/dev/stdin`
# or `docker load`.
#
# No Entrypoint and no Cmd: the chart names the binary outright, which is what
# lets one image be either the daemon or the web service.
{
  lib,
  dockerTools,
  cacert,
  runCommand,
  domaind,
  domain-service,
  frontend,
  version,
  name ? "cr.shine.town/sshine/domain-service",
  tag ? "latest",
}:
dockerTools.streamLayeredImage {
  inherit name tag;

  created = "1970-01-01T00:00:00Z";

  contents = [
    domaind
    domain-service
    cacert
    (runCommand "domain-service-image-etc" { } ''
      mkdir -p $out/etc $out/usr/share/domain-service $out/tmp $out/var/lib/domain-service
      chmod 1777 $out/tmp

      # Without nsswitch.conf glibc does not consult DNS, and the daemon's
      # upstream resolver names never resolve.
      echo 'hosts: files dns' > $out/etc/nsswitch.conf

      # 65534 matches the chart's securityContext. runAsNonRoot wants a
      # passwd entry to exist for the uid it is given.
      echo 'nobody:x:65534:65534:nobody:/nonexistent:/sbin/nologin' > $out/etc/passwd
      echo 'nogroup:x:65534:' > $out/etc/group

      cp -r ${frontend}/* $out/usr/share/domain-service/
    '')
  ];

  config = {
    User = "65534:65534";
    Env = [
      "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
      "TMPDIR=/tmp"
    ];
    ExposedPorts = {
      "8080/tcp" = { };
      "9090/tcp" = { };
    };
    Labels = {
      "org.opencontainers.image.source" = "https://github.com/sshine/porkbun-rs";
      "org.opencontainers.image.licenses" = "MIT OR Apache-2.0";
      "org.opencontainers.image.description" =
        "domain-service: domain availability lookup daemon and web service";
      "org.opencontainers.image.version" = version;
    };
  };

  meta.platforms = lib.platforms.linux;
}
