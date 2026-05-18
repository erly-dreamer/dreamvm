# TLS test fixtures

In-tree PEM material for the `realotp` integration test (which spawns a
real OTP node with `-proto_dist inet_tls`) and the cross-test
`adapter_swap` integration test (which uses `TlsMode::Insecure` and
ignores the CA / client material).

## Files

- `ca.pem` / `ca.key` -- self-signed test CA. Common Name: `Rizer Test CA`.
- `server.pem` / `server.key` -- server cert signed by the test CA.
  Common Name: `localhost`. SANs: `DNS:localhost`, `IP:127.0.0.1`.
- `client.pem` / `client.key` -- client cert signed by the test CA.
  Common Name: `test-client`.
- `ssl_dist.conf` -- OTP `-ssl_dist_optfile` template with
  `PLACEHOLDER_*` path tokens. The realotp test rewrites this file to
  a temp directory at runtime, substituting absolute paths to the
  files above.

## Expiry

All three certs expire **2036-05-15**. A decade out, but mortal -- when
the date approaches the tests will start failing with cert-validity
errors. Regenerate via the `tests/gen_certs.rs` module: it produces
the same shape in-memory via `rcgen`. To refresh the committed PEMs,
extend that module with a small `#[test] #[ignore]` binary that writes
each cert / key to this directory, run it under `--include-ignored`,
and commit the new fixtures.

The unit-test suite (in `tests/unit.rs`) generates its own certs at
test time via `gen_certs::generate_test_certs()` and does not depend
on the committed PEMs.
