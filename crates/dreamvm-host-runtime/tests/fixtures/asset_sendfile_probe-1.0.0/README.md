# Immutable asset sendfile fixture

Real BEAM file and socket loopback behavior used by `application_bundle_sendfile`.
The same module runs against pinned stock OTP for host-file semantics and
against DREAM for equivalent host and immutable application-bundle sources.

Regenerate from the repository root with the pinned toolchain:

```sh
mise exec -- erlc +debug_info +deterministic \
  -o crates/dreamvm-host-runtime/tests/fixtures/asset_sendfile_probe-1.0.0/ebin \
  crates/dreamvm-host-runtime/tests/fixtures/asset_sendfile_probe-1.0.0/src/asset_sendfile_probe.erl
```

The producer is OTP 29.1.2. The asset is generated deterministically in the
Rust test; no captured network data or machine-local path is committed.

This artifact lives outside the crate `fixtures/` provenance manifest that
`cargo xtask check-fixture-provenance` fingerprints; the regeneration command
above is its provenance owner.
