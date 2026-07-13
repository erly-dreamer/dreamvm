# Application-bundle fixture

`bundle_probe-1.0.0` is an already-built OTP application tree used by the
clean-runtime `dreamvm build` acceptance test. Regenerate its BEAM file with the
repository-pinned OTP compiler from the fixture directory:

```bash
cd crates/dreamvm-cli/tests/fixtures/application_bundle/bundle_probe-1.0.0
mise exec -- erlc +deterministic -o ebin src/bundle_probe.erl
```

Before committing, verify that compiler metadata did not capture a checkout
path:

```bash
strings ebin/bundle_probe.beam | rg '/home|/projects/'
```

The command should produce no output.
