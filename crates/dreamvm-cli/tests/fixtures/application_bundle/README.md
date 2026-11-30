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

The committed `.beam` files record compiler version `10.0.1` in their
`compile_info` chunk, which is older than the compiler the repository pin now
provides. They behave the same, and a regeneration with the commands above
refreshes the recorded version.

Before committing regenerated files, inspect the compiler metadata directly.
With `+deterministic` it holds only the compiler version, and no source path or
checkout directory:

```bash
for f in */ebin/*.beam; do
  mise exec -- erl -noshell -eval \
    '{ok,{_,[{compile_info,I}]}} = beam_lib:chunks(hd(init:get_plain_arguments()), [compile_info]),
     io:format("~p~n", [I]), halt().' -extra "$f"
done
```

Each line should print `[{version,"<compiler version>"}]` and nothing else.
