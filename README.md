# porkbun-rs and domain-service

`porkbun-rs` is the [Porkbun API v3][api] lookup library: the typed async
client and the shared domain, price and queue types. The service built on it is
`domain-service`: a persistent daemon (`domaind`), an Axum web service, a Leptos
frontend, and a Helm chart.

The short version: enter a base name, see every approved TLD with availability,
registration price, renewal price and the status Porkbun actually reported.

## The pieces

| Path | What it is |
| --- | --- |
| `crates/porkbun-core` | Domain, gTLD, price and result types; client-side sorting; the NS pre-filter. No HTTP. |
| `crates/porkbun-api` | The async Porkbun client, its bounded priority queue, the rate limiter, retries and the price cache. |
| `crates/domaind` | The daemon: persisted jobs, the NS pre-filter, the Porkbun pipeline, an internal JSON API and Prometheus metrics. |
| `crates/domain-service` | Axum web service: serves the Leptos bundle, proxies lookups to the daemon, exposes the searchable TLD pool and proxies metrics. |
| `crates/domain-service-frontend` | Leptos 0.8 CSR, compiled to WebAssembly and served as static files. |
| `deploy/helm/domain-service` | The chart: daemon, web service, Services, the gTLD ConfigMap, probes, resources and PDBs. It never holds a secret. |
| `e2e` | Playwright suite against the real web service and a deterministic fixture daemon. |
| `config/gtlds.txt` | Porkbun's full approved suffix list, one per line; the daemon accepts nothing else. Shipped as a ConfigMap. |
| `config/tlds.jsonl` | The searchable pool the browser may choose from, one compact JSON object per line with first-year and renewal prices. Shipped as a ConfigMap and generated from the Porkbun price table. |

The daemon is the only process that talks to Porkbun. The web service submits a
job and polls it, which is what keeps one rate limiter authoritative for the
whole account. The client queue lives in `porkbun-api`, so the daemon, tests and
any future caller share the same batching and pacing.

The worker gives batch and interactive jobs separate concurrency slots, so an
interactive lookup reaches the queue while a batch job is still walking its
TLDs. At the claim level, interactive jobs go first, but a batch job older than
30 seconds is promoted so a steady stream of web lookups cannot starve it.
Within Porkbun's budget, the client queue gives interactive checks the same
protection.

## The verified Porkbun limits

The spec this project was built from said “200 requests per minute”. The
[current Porkbun OpenAPI spec][spec] (v3.121 at the time of writing) says
something more precise, and the client models what the server documents rather
than the shorthand:

- **Bulk** `POST /domain/checkDomain`: **200 domains per 60 seconds per
  account**, counted in **domains**, max 25 per call, in its own bucket.
  `x-ratelimit` says: `"requests": 200, "window": 60, "scope": "account", "note": "Counted in DOMAINS, not requests, in its own bucket … Max 25 domains per call."`
- **Single** `POST /domain/checkDomain/{domain}`: **10 checks per 10 seconds**
  per account, in a separate bucket.
- **Sustained bulk checking**: an account that checks ~1,800 names over three
  hours while registering little of what it checks gets **50 names per 5
  minutes** for 24 hours. The server reports this as
  `RATE_LIMIT_EXCEEDED` with `reason: "SUSTAINED_BULK_CHECKING"` and a
  `retryAfter`. The client turns that bucket on when it sees it; it is off by
  default so normal use is not capped at 600 names an hour.
- Responses carry `X-RateLimit-Limit`, `-Remaining`, `-Reset`, `-Window` and
  `-Mode`, plus `Retry-After` on a 429. The limiter reads all of them, and keys
  its cost on `limits.countedIn` (or `X-RateLimit-Mode`) when present.

The bulk endpoint is the one the queue uses, even for one name: 25 names per
request is materially less work for Porkbun, and the budget is counted in
domains either way. The defaults are configurable (`--bulk-limit`,
`--bulk-window`, `--single-limit`, `--single-window`), and the limiter updates
itself from the server's answer.

NS resolution has its own bucket, because it never reaches Porkbun. The default
is deliberately more aggressive than the API budget but still polite: **30
names per second** (`--ns-rate-limit`, `--ns-rate-window`), with eight
concurrent DNS checks. A 469-suffix search spends most of its time doing NS
work, so this keeps that stage to seconds without turning the public resolvers
into a personal scanning service.

Sources:

- [Porkbun API documentation][api]
- [OpenAPI spec][spec] — the `x-ratelimit` vendor extension on the two
  `checkDomain` operations
- [Flat reference][llms] — the Rate limiting section

## The pipeline

1. **Candidates.** A validated single label is crossed with the suffixes the
   request selected from `config/tlds.jsonl`; the daemon rejects a suffix that
   is not in its approved `config/gtlds.txt`. A full domain is rejected: the
   frontend may not add a TLD.
1. **NS pre-filter.** A name with NS records is delegated and therefore taken.
   It is stored as taken with `price_source: ns_delegation` and never reaches
   Porkbun. NXDOMAIN and “no NS” pass through. SERVFAIL and timeouts are
   retried and then passed through as unknown — never classified as available.
   The recursive answer is confirmed at the TLD's authoritative nameservers
   where they can be reached.
1. **Porkbun.** Surviving names are enqueued through the client queue, which
   coalesces them into batches of up to 25 and paces them against the limiter.
   Porkbun remains the final authority.
1. **Persist and expose.** Results carry a timestamp and a price source:
   `porkbun_check`, `pricing_table` (the public fallback), `ns_delegation`, or
   `none`.

Porkbun's `invalid` array is a distinct outcome, not an error and not
“unavailable”. `unresolved` (the registry did not answer) and a missing entry
are also distinct, and are reported as `unknown`.

The committed list is Porkbun's **full** `pricing/get` catalog: 915 suffixes,
including multi-label suffixes (`co.uk`, `com.au`) and punycode IDNs. A lookup
against all of them is a scanning-shaped workload: it spends the 200-domain
budget for about five minutes and can trip Porkbun's sustained-checking policy.
`config/gtlds.txt` is a plain text file; delete the lines you do not want. Blank
lines and lines beginning with `#` are ignored, and multi-label suffixes are
valid entries.

`config/tlds.jsonl` is the smaller list the browser is allowed to offer: 469
suffixes with a first-year and a renewal price, one compact JSON object per
line. It is generated from the public price table by keeping a suffix only when
Porkbun showed a price for it, and it is sorted by suffix. The web service
serves it at `/api/tlds` and rejects a lookup that names anything outside it,
so it is also the practical ceiling on how much one search can spend.

## Running it

```console
$ nix develop
$ just secrets-init         # once per machine; configure the default provider
$ just seed-porkbun-keys    # prompts for the API key, then the secret API key
$ just run-daemon           # credentials only for this command
$ just run-web              # in another shell
```

`seed-porkbun-keys` is the local keyring seed. The cluster's equivalent is
`just seed-domain-service-api-keys` in `kubenix-cluster`, which writes both keys to
Vault for the VaultStaticSecret.

`just run-daemon` injects the two credentials through `secretspec run`; they
are never written to a file, a log or the Nix store. The web service needs no
Porkbun credentials because it never calls Porkbun.

Or run the whole check suite:

```console
$ just ci            # fmt, clippy, tests, chart render/validate
$ just flake-check   # nix flake check, including the Playwright suite
```

## Tests

- **Unit:** request building, prices, sorting, the weighted sliding-window
  limiter (with Tokio's paused clock), backoff, queue ordering, priority,
  starvation, bounded capacity, shutdown, the gTLD model and the NS classifier.
- **Mocked HTTP:** every endpoint used, including 429 with `Retry-After`, 5xx
  retries, error envelopes with HTTP 200, malformed JSON, `invalid` and
  `unresolved`, duplicate removal, 25-name batching and the cached public
  price table.
- **Load-shaped:** ten names, a five-domain budget, a mocked server and a
  paused clock; two batches of five, and the second waits a full window.
- **Queue:** coalescing, the 25-name ceiling, interactive-before-batch, batch
  promotion after the starvation grace, drain-on-shutdown, snapshots and
  backpressure.
- **Live:** `crates/porkbun-api/tests/live.rs`, `#[ignore]`d, using `ping` and
  `pricing/get` only. Run with `just live-test`. No bulk checks in CI.
- **Browser:** `just e2e`, Playwright from Nix with `PLAYWRIGHT_BROWSERS_PATH`,
  no runtime download. See `e2e/README.md`.

The reference repositories do not measure coverage; neither does this one.

## Helm and the cluster

The chart is published as an OCI artifact and vendored into the cluster by its
`charts.toml`. It renders a daemon Deployment with a ReadWriteOnce SQLite
volume, a web Deployment, ClusterIP Services, the gTLD ConfigMap, probes,
resource limits, and PodDisruptionBudgets. The API keys are a `secretKeyRef`
to an existing Secret; the chart never contains values.

`helm template` and `kubeconform` run in `just chart-check` and in
`nix flake check`; the same check extracts the rendered ConfigMap and compares
both byte-for-byte with `config/gtlds.txt` and `config/tlds.jsonl`.

## Known limits and deliberate choices

- One daemon replica. SQLite on a ReadWriteOnce volume, with `Recreate`; jobs
  are persisted and `running` ones are requeued on startup. More replicas need
  a shared database and a distributed limiter, which is a different design.
- ASCII labels only. IDNs and non-ASCII TLDs are not accepted yet; the Porkbun
  response's `idnLanguages` is parsed but not surfaced.
- The price fallback table is refreshed lazily, with a six-hour TTL, and a
  stale table is preferred to an empty price column when refresh fails.
- Availability checks are reads; retrying one is safe. Writes are not part of
  this toolkit, and the client has no method that would retry one.

## License

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

[api]: https://porkbun.com/api/json/v3/documentation
[llms]: https://porkbun.com/llms-full.txt
[spec]: https://porkbun.com/api/json/v3/spec
