# Compare with OTP and bring a failing schedule home

A lease lets one worker publish a report. You can ask stock Erlang/OTP what a
late writer should see, then ask DREAM to try different orders of delivery
when two workers compete. The first check compares return values. The second
can leave you a file that replays the moment both workers thought they owned
the report.

Use the [job lease project](../../../examples/12-deterministic-sim-and-chaos/README.md)
as the layout for your application repository. The paths below start in
the directory containing its `dreamvm.toml`, Erlang modules in `src/`, and
Rust test crate in `rust/`. For a different project, choose its own module
and zero-argument scenario entry.

## Compare the same bytecode on both runtimes

Commit these tool pins in your project's `mise.toml`. OTP supplies the
reference runtime and compiler, rebar3 builds the Erlang project for the
simulator, and the Elixir build matches the same OTP major version.

```toml
[tools]
erlang = "29.1.2"
elixir = "1.20.5-otp-29"
rebar = "3.25.1"
rust = "1.100.0"
```

Add the test harness to `rust/Cargo.toml` and commit the resulting
`rust/Cargo.lock` so CI uses the dependency versions you tested.

```toml
[dev-dependencies]
dreamvm-test = "0.1"
```

Save this as `rust/tests/lease_oracle.rs`. The test attribute supplies a
fresh DREAM test VM with the OTP libraries on its code path. The oracle
itself is an independent stock Erlang process. Both receive the bytes
compiled from the same file your application uses.

```rust
use dreamvm_test::{Atom, OtpOracle, OwnedTerm, TestVmError, Vm};

#[dreamvm_test::test(otp)]
fn late_writer_sees_the_current_epoch(vm: &mut Vm) -> Result<(), TestVmError> {
    let lease = OtpOracle::compile_erl_fixture(include_str!("../../src/job_lease_fenced.erl"))?;
    vm.load_beam(&lease.bytes)?;
    let module = "job_lease_fenced";
    let mut state = vm.assert_matches_otp(module, "new", &[OwnedTerm::from_i64(60)])?;
    for (name, time) in [("west", 0), ("east", 61)] {
        let args = [OwnedTerm::from_atom(Atom::known(name)), OwnedTerm::from_i64(time), state];
        let grant = vm.assert_matches_otp(module, "acquire", &args)?;
        let (_, updated): ((Atom, i64), OwnedTerm) = grant.decode()?;
        state = updated;
    }

    let late = [OwnedTerm::from_atom(Atom::known("west")), OwnedTerm::from_i64(1), state];
    let result = vm.assert_matches_otp(module, "commit", &late)?;
    let ((error, (reason, submitted, current)), _state): ((Atom, (Atom, i64, i64)), OwnedTerm) =
        result.decode()?;
    assert_eq!((error.as_str(), reason.as_str()), ("error", "stale_epoch"));
    assert_eq!((submitted, current), (1, 2));
    Ok(())
}
```

Run `mise install` and then
`mise exec -- cargo test --manifest-path rust/Cargo.toml --test lease_oracle`.
The west worker held grant 1 until its lease expired. By the time it tries
to commit, the east worker holds grant 2, so the reply contains
`{error,{stale_epoch,1,2}}` along with the unchanged lease. If the two
runtimes disagree anywhere in the returned term, the harness reports the
difference before the Rust assertion runs. For a test that expects an
exception, see [Test from Rust and BEAM](../testing-and-sim/01-testing-rust-and-beam.md).

## Keep the first failing schedule

This GitHub Actions workflow uses a Linux runner labeled `dreamvm-0.1`
with the matching [DREAM CLI installed](../install.md) and available on
`PATH`. Use a fresh checkout for each job. Put the workflow in
`.github/workflows/lease.yml` at the root of your application repository.

```yaml
name: Lease checks
on: [push, workflow_dispatch]

jobs:
  lease:
    runs-on: [self-hosted, linux, dreamvm-0.1]
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@v4
      - uses: jdx/mise-action@v2
      - name: Compare with stock OTP
        run: mise exec -- cargo test --locked --manifest-path rust/Cargo.toml --test lease_oracle
      - name: Exercise the lease across schedules
        id: sweep
        run: |
          mkdir -p failures
          mise exec -- dreamvm test --sim --module lease_sim_suite --function run_fenced_cluster \
            --nodes 3 --schedulers 2 --seed 0x51A02026 --seeds 100 --chaos net,vfs \
            --max-turns 50000 --out-reproducer failures/lease.sim.cbor
      - name: Keep the counterexample
        if: failure() && steps.sweep.outcome == 'failure' && hashFiles('failures/*.sim.cbor') != ''
        uses: actions/upload-artifact@v4
        with:
          name: lease-${{ github.sha }}
          path: failures/*.sim.cbor
          if-no-files-found: error
```

The simulator starts at the given seed and tries consecutive seeds. It
varies network and virtual filesystem faults, stopping at the first failing
seed to shrink and save it. A scenario failure keeps the job red after
upload. A build or toolchain error can fail the job before there is a
schedule to save.

## Replay the CI artifact

Download the artifact from the failed run, extract `lease.sim.cbor` into
the project directory, and check out the revision named on the artifact.
Use the same CLI and tool pins as CI. The file carries the schedule and
faults, while the project supplies the bytecode.

```sh
mise exec -- dreamvm test --sim --replay lease.sim.cbor --json
```

On the failing revision, look for `"outcome":"reproduced"` and
`"bit_identical_digest":true`. Exit status 1 here means you can observe the
original failure locally. After fixing the code, replay the same artifact
and look for `"outcome":"resolved"` with status 0.

To practice before you have a regression, change just the workflow's entry
to `run_buggy_cluster` on a practice branch. You can follow the two grants
through the [unfenced and fenced lease runs](../testing-and-sim/03-chaos-and-shrinking.md).
