# DREAM LiveView Wire and Browser Parity Harness

This acceptance crate verifies `dreamvm-liveview` against independent stock
Phoenix LiveView modules running on pinned OTP over real HTTPS, WebSocket,
long-poll, and headless Chromium (Playwright) transports.

## Layout

- `src/main.rs`: flat counter LiveView (`/`), VM bootstrap, and stdin test
  control protocol (`pid`, `tick`, `snapshot`, `retired`, `quit`).
- `src/structural.rs`: `/structure` route exercising nested and optional
  components, keyed HTML and `heex_svg!` rows, forms, opaque internal routes,
  patch/navigate routing, and a call to a native Rust service.
- `tests/liveview_wire.rs`: browser-free differential HTTPS, WebSocket,
  long-poll, and stalled TLS shutdown comparisons between DREAM and stock
  Phoenix.
- `tests/host_contract/mod.rs`: callbacks that await a Rust service on the real
  Phoenix channel: PubSub identity, timeouts, caught and uncaught exceptions,
  cancellation, reconnect, and single-scheduler fairness (linked into
  `liveview_wire`).
- `tests/leaf_contract/`: a hot-reloaded leaf view behind the same Phoenix
  channel: PubSub, a nested re-entrant BIF, a panic, and the diffs Phoenix sends
  across reloads (linked into `liveview_wire`). `view.rs` is the leaf's source.
- `tests/liveview_browser.rs` and `tests/structural_browser.cjs`: real
  LiveSocket browser qualification across WebSocket and long-poll transports via
  Playwright and Chromium.
- `beam/`: self-contained Phoenix Mix project (`lib/tokenboard/` and
  `test_support/` stock LiveView counterparts compiled under `MIX_ENV=test`).

## Run

Compile all binaries and test targets without starting Phoenix:

```console
just liveview-parity-check
```

Prepare the locked `MIX_ENV=test` Phoenix beam tree in a dedicated build and
deps directory under the worktree's Cargo target directory (using the offline
Hex cache when seeded, exporting `DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT`) and run
the browser-free wire and host-contract parity suite:

```console
just liveview-parity
```

### Browser Qualification Prerequisites (`just liveview-parity-browser`)

The headless browser suite requires:

1. `node` (Node.js) available via `mise exec -- node` or `PATH`.
2. An installed `playwright` Node package (`DREAMVM_PLAYWRIGHT_MODULE`).
3. A Chromium executable (`DREAMVM_CHROMIUM`).

Run the browser qualification suite with:

```console
export DREAMVM_PLAYWRIGHT_MODULE="/path/to/playwright"
export DREAMVM_CHROMIUM="/path/to/chromium"
just liveview-parity-browser
```
