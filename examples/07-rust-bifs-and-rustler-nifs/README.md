# Example 07: Rust BIFs and Rustler NIFs

## The Everyday Problem

An Elixir service receives webhooks from a payment provider. Every delivery
carries an HMAC-SHA256 signature that must be checked before the payload is
trusted, and busy hours bring batches of thousands of deliveries. Hashing is
CPU work that Elixir teams usually move into native code.

On stock Erlang/OTP that native code is a NIF: a shared library loaded into
the VM. NIFs are fast, but a NIF that runs too long holds up the scheduler it
runs on, and the build has to produce a `.so` file in the right place. Many
teams already have NIFs written with Rustler. This example shows two ways to
write the native code on DREAM, side by side: DREAM's own typed native
functions, and an existing Rustler crate that DREAM compiles and links without
changes to its Rust source or its Elixir wrapper.

## New Concepts in Plain English

- **Typed native functions (`#[bif(module = "...", typed)]`):** A plain Rust
  function becomes a function of a BEAM module. `verify_signature` in
  `native/webhook_bifs` is called from Elixir as
  `:webhook_fast_bif.verify_signature(secret, header, body)`. DREAM decodes the
  Elixir arguments into the Rust parameter types and encodes the result, so a
  Rust `Result<i64, SignatureError>` arrives as `{:ok, 1700000000}` or
  `{:error, :bad_signature}`. Arguments that do not decode raise
  `ArgumentError`, as they would for any built-in function. A function on a
  normal scheduler should finish quickly, so `verify_signature` checks sizes
  before decoding or hashing anything: a signature must be exactly 64 hex
  digits, and a payload over 64 KiB is `{:error, :payload_too_large}`.
- **Companion modules (`companion_modules` in `dreamvm.toml`):** DREAM writes a
  small `.beam` file for `webhook_fast_bif` and loads it before Mix starts, so
  the Elixir compiler checks calls to it like calls to any other module, and
  `code:which/1` finds it.
- **Dirty CPU work (`schedule = "dirty_cpu"`):** BEAM schedulers share time
  between many processes. A call that computes for milliseconds should not
  hold one of them, so `digest_batch` runs on DREAM's separate dirty CPU
  threads. These functions take owned arguments such as `Bytes` instead of
  `&[u8]`, and the compiler rejects borrowed ones.
- **An unchanged Rustler crate (`#[rustler::nif]`, `ResourceArc`):**
  `native/legacy_rustler` is ordinary Rustler 0.37 code, and
  `WebhookHmac.LegacyNif` is the usual Elixir wrapper whose `@on_load` calls
  `:erlang.load_nif/2`. DREAM builds the crate against its Rustler-compatible
  crate and links it into the VM, so `load_nif` succeeds without a `.so` file.
  `ResourceArc<RollingWindow>` is Rust state that Elixir holds as an opaque
  reference.
- **A panic is an exception, not a crash:** When Rust code panics (for
  example an `unwrap` on bad input), Rustler stops that one NIF call and
  raises the Elixir error `:nif_panicked` in the calling process. Elixir code
  can catch it like any other error, and later NIF calls keep working. For
  Rust developers: this is the BEAM's usual "let it fail" model, applied to
  one call instead of the whole program.

## Step-by-Step Walkthrough

`dreamvm run` builds both Rust crates, loads them into the VM, compiles the Mix
project, and calls `WebhookHmac.Walkthrough.run/0`:

1. **Step 1 - Call a `#[bif(typed)]` function from Elixir:** A body signed
   with OTP's `:crypto` verifies and returns its timestamp. The same header
   with a changed body is `{:error, :bad_signature}`.
2. **Step 2 - Fingerprint a batch on a dirty CPU thread:** `digest_batch/1`
   returns the SHA-256 of 2,000 payloads in one call.
3. **Step 3 - Run the unchanged Rustler NIF:** `normalize_headers/1` lowercases
   header names and trims values. A `RollingWindow` that holds two entries
   records `a, b, a, c, a` and reports which ones were new. A non-numeric
   `Content-Length` makes the NIF's `unwrap` panic; Elixir catches
   `:nif_panicked`, and the next call to the window still works.
4. **Step 4 - Accept a batch with both kinds of native code:**
   `Verifier.accept_batch/3` checks every signature with the typed BIF,
   fingerprints the signed payloads on a dirty CPU thread, and uses the Rustler
   window to drop a repeated delivery. One forged and one repeated delivery
   are dropped.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `native/webhook_bifs/src/lib.rs` | **DREAM (Rust)** | `verify_signature` (normal scheduler), `digest_batch` (`schedule = "dirty_cpu"`), and a plain Rust unit test that calls `verify_signature` directly |
| `native/legacy_rustler/src/lib.rs` | **DREAM (Rustler)** | An unchanged Rustler crate: `normalize_headers` and the `ResourceArc<RollingWindow>` functions |
| `lib/webhook_hmac/legacy_nif.ex` | **DREAM (Elixir)** | The standard `@on_load` wrapper for the Rustler crate |
| `lib/webhook_hmac/verifier.ex` | **DREAM (Elixir)** | Combines `:webhook_fast_bif` and `WebhookHmac.LegacyNif` to accept webhook batches |
| `lib/webhook_hmac/sender.ex` | **Host Support** | Builds signed deliveries the way the provider sends them, using `:crypto` |
| `lib/webhook_hmac/walkthrough.ex` | **Entrypoint** | Runs Steps 1-4 for `dreamvm run` |
| `test/webhook_hmac_test.exs` | **Tests (ExUnit)** | Signatures checked against `:crypto`, batch digests, the Rustler window, and batch acceptance |
| `dreamvm.toml` | **Config** | The Mix project, its entry point, the Rust workspace, and `companion_modules` |
| `native/Cargo.toml` | **Build Manifest** | The Cargo workspace holding both Rust crates |
| `native/webhook_bifs/Cargo.toml`, `native/legacy_rustler/Cargo.toml` | **Build Manifest** | Each crate's dependencies; the Rustler crate builds a `cdylib` for stock OTP and an `rlib` that DREAM links |
| `mix.exs` | **Build Manifest** | The `webhook_hmac` Mix project |

The project uses the default `dreamvm` profile, which links the BEAM engine,
OTP and Elixir support, native functions, and the Rustler-compatible crate.

## Run and Test

```bash
cd examples/07-rust-bifs-and-rustler-nifs
dreamvm run
dreamvm test
```

`dreamvm test` runs the ExUnit suite with both crates loaded, then `cargo test`
on the Rust workspace, where a `#[bif]` function is an ordinary Rust function. The deliberate panic in Step 3 and in the tests also
prints Rust's usual `panicked at ...` message on stderr.

Expected output from `dreamvm run`:

```text
Step 1: signed body   -> {:ok, 1700000000}
Step 1: tampered body -> {:error, :bad_signature}
Step 2: fingerprinted 2000 payloads; the first is d209196fbc6d465f...
Step 3: normalized headers -> %{"webhook-signature" => "t=1,v1=00"}
Step 3: a window of 2 records a, b, a, c, a -> [true, true, false, true, true]
Step 3: a Rust panic in the NIF -> {:caught, :nif_panicked}; next NIF call -> true
Step 4: accepted ["{\"id\":10}", "{\"id\":11}"] from 4 deliveries (one forged, one repeated)
```

### Try It Live

`dreamvm build` packages the VM, the compiled Elixir application, and both Rust
crates into one executable at `build/webhook_hmac`, with the Rustler crate
linked in. `run` starts the same walkthrough from that executable:

```bash
dreamvm build
./build/webhook_hmac run
./build/webhook_hmac inspect rustler-compatibility
```

`inspect rustler-compatibility` lists the Rustler crates linked into the
executable, with each NIF, its scheduler, and its resource types:

```text
Rustler crates: 1
- legacy_rustler (manifest rustler_shim=true source=path:native/legacy_rustler; linked_surface=true)
  Elixir.WebhookHmac.LegacyNif: 4 NIF(s), 1 resource(s), load_callback=false
    normalize_headers/1 [process] schedule=normal cost=1 disposition=rustler-report-only
    window_new/1 [process] schedule=normal cost=1 disposition=rustler-report-only
    window_record/2 [process] schedule=normal cost=1 disposition=rustler-report-only
    window_size/1 [process] schedule=normal cost=1 disposition=rustler-report-only
```
