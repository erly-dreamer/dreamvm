# Application-bundle fixture

`bundle_probe-1.0.0` and `dependency_probe-2.0.0` are already-built OTP
application trees used by the clean-runtime `dreamvm build` acceptance test.
The first calls the second; both read their embedded `.app` and `priv` files.
Regenerate their BEAM files with the repository-pinned OTP compiler:

```bash
cd crates/dreamvm-cli/tests/fixtures/application_bundle
mise exec -- erlc +deterministic -o bundle_probe-1.0.0/ebin \
  bundle_probe-1.0.0/src/bundle_probe.erl
mise exec -- erlc +deterministic -o dependency_probe-2.0.0/ebin \
  dependency_probe-2.0.0/src/dependency_probe.erl
```

Before committing, verify that compiler metadata did not capture a checkout
path:

```bash
strings */ebin/*.beam | rg '/home|/projects/'
```

The command should produce no output.
