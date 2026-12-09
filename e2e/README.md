# Browser end-to-end tests

The suite drives the real `domain-service` and the real wasm bundle, with a
deterministic fixture daemon standing in for `domaind`. It makes no Porkbun
call and needs no credentials.

## Run it

```console
$ nix develop
$ just e2e
```

`just e2e` builds `domain-service`, builds the frontend with Nix, then runs
Playwright. Playwright starts both servers itself:

- `fixture-daemon.mjs` on `127.0.0.1:18080`
- `serve-web.sh` on `127.0.0.1:18081` (health on `18082`)

The browsers come from the flake's `playwright-driver.browsers`; nothing is
downloaded at run time. `PLAYWRIGHT_BROWSERS_PATH` is set by the devshell.

A single spec, or headed debugging (needs a full Chromium build):

```console
$ just e2e tests/lookup.spec.ts
$ PW_HEADED=1 just e2e
```

The devshell intentionally keeps only `chromium_headless_shell`; the headed
path needs `withChromium = true` in `nix/_playwright.nix`.

## How an agent should use it

1. Run `just e2e` from the repository root.
1. If a test fails, read `e2e/test-results/` and the HTML report in
   `e2e/playwright-report/`.
1. To inspect a failure visually, run with `PW_HEADED=1` after enabling the
   headed browser set, or use `playwright show-trace <trace.zip>`.
1. The fixture's state machine is deliberate: each read of a job advances it
   from `queued` to `running` to `done`. A test that polls faster than the
   page is still deterministic because the fixture, not the wall clock,
   decides the sequence.

## What is covered

- the queued, running and done statuses, announced through `role="status"`;
- the default order (available first, then cheapest registration, then TLD);
- each sort mode, and the guarantee that sorting adds no lookup requests;
- keyboard submission;
- a full domain being rejected before it reaches the daemon;
- the table's real headers and caption, and a phone-width layout.

## What is not covered

The pipeline itself — NS delegation, batching, persistence — is covered by
the Rust tests. The fixture daemon deliberately answers without doing any of
it.
