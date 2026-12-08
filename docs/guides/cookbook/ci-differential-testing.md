# Test against OTP and replay CI failures

Use the Rust `OtpOracle` job to check a return value against stock Erlang.
For timing or fault failures, the [seed sweep](#sweep-fault-schedules-and-upload-the-first-failure)
and [replay](#replay-a-counterexample-before-and-after-a-fix) jobs run BEAM
code directly with Erlang/Elixir and the DREAM CLI. You can use them without Rust or Cargo.

- [Pin the CI toolchain](#pin-the-ci-toolchain)
- [Compare Erlang and Elixir functions with OTP](#compare-erlang-and-elixir-functions-with-otp)
- [Sweep fault schedules and upload the first failure](#sweep-fault-schedules-and-upload-the-first-failure)
- [Replay a counterexample before and after a fix](#replay-a-counterexample-before-and-after-a-fix)

## Pin the CI toolchain

Keep test modules in `fixtures/` and use a Linux runner with the
[matching DREAM CLI](../start/01-install.md) on its path. Only the oracle job also
needs Rustup and a Rust crate at the repository root. For Erlang-only CI,
keep the `.erl` fixtures and omit `elixir-version` in each setup step.

- OTP is Erlang's runtime and libraries. `erlc` and `elixirc` compile Erlang and Elixir into bytecode.
- An `ebin` directory holds compiled modules. Pass it to the simulator with `--pa` to load them.
- In `run/0`, `/0` means zero arguments. Elixir's `:ok` is Erlang's atom `ok`, and Erlang's `<<"text">>` is a binary like Elixir's `"text"`.

```yaml
name: BEAM checks
on: [push, workflow_dispatch]
jobs:
  oracle:
    runs-on: [self-hosted, linux, dreamvm-0.1]
    permissions:
      contents: read
    env:
      RUSTUP_TOOLCHAIN: "1.100.0"
    steps:
      - uses: actions/checkout@v4
      - uses: erlef/setup-beam@v1
        with:
          otp-version: "29.1.2"
          elixir-version: "1.20.5"
          version-type: strict
      - run: rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal
      - name: Build BEAM fixtures
        run: |
          mkdir -p fixtures/ebin
          erlc -o fixtures/ebin fixtures/lease_gate.erl
          if [ -f fixtures/lease_gate.ex ]; then
            elixirc -o fixtures/ebin fixtures/lease_gate.ex
          fi
      - run: cargo test --locked --test lease_oracle
```

Save the workflow in `.github/workflows/beam.yml`. For the oracle job, add
`dreamvm-test = "0.1"` under `[dev-dependencies]` and commit `Cargo.lock`.
The oracle needs stock OTP's `erl` on the test process's path.

## Compare Erlang and Elixir functions with OTP

Check a writer's grant before accepting a value. These modules express the
same rule in either language. Each keeps the latest grant alongside the
value, so a client can see which grant it needs after a stale write.

<table>
<tr><th>Erlang: <code>fixtures/lease_gate.erl</code></th><th>Elixir: <code>fixtures/lease_gate.ex</code></th></tr>
<tr><td valign="top">

```erlang
-module(lease_gate).
-export([new/1, take/1, commit/3]).

new(Value) ->
    {0, Value}.

take({Epoch, Value}) ->
    {Epoch + 1, Value}.

commit(Submitted, Value, {Current, _Old})
  when Submitted =:= Current ->
    {ok, {Current, Value}};
commit(Submitted, _Value, {Current, Old}) ->
    {{error, {stale_epoch, Submitted, Current}},
     {Current, Old}}.
```

</td><td valign="top">

```elixir
defmodule LeaseGate do
  def new(value), do: {0, value}

  def take({epoch, value}) do
    {epoch + 1, value}
  end

  def commit(epoch, value, {epoch, _old}) do
    {:ok, {epoch, value}}
  end

  def commit(submitted, _value, {current, old}) do
    {{:error, {:stale_epoch, submitted, current}},
     {current, old}}
  end
end
```

</td></tr>
</table>

Build the fixtures with the workflow commands, then put this test in
`tests/lease_oracle.rs`. `OtpOracle` can compile Erlang source directly,
whereas Elixir modules are loaded from the `.beam` bytes that `elixirc` wrote
(keeping the `Elixir.` prefix in the module name). Use
`#[dreamvm_test::test(elixir)]` whenever your test loads Elixir modules that
call Elixir's standard library. For Erlang alone, use
`#[dreamvm_test::test(otp)]`, omit the `include_bytes!` line, and keep only
`"lease_gate"` in the loop's module list.

```rust,ignore
use dreamvm_test::{Atom, OtpOracle, OwnedTerm, TestVmError, Vm};

#[dreamvm_test::test(elixir)]
fn stale_writer_keeps_the_old_value(vm: &mut Vm) -> Result<(), TestVmError> {
    let erl = OtpOracle::compile_erl_fixture(include_str!("../fixtures/lease_gate.erl"))?;
    vm.load_beam(&erl.bytes)?;
    vm.load_beam(include_bytes!("../fixtures/ebin/Elixir.LeaseGate.beam"))?;

    for module in ["lease_gate", "Elixir.LeaseGate"] {
        let n = OwnedTerm::from_i64;
        let initial = vm.assert_matches_otp(module, "new", &[n(14)])?;
        let taken = vm.assert_matches_otp(module, "take", &[initial])?;
        let result = vm.assert_matches_otp(module, "commit", &[n(0), n(99), taken])?;
        let ((error, (reason, sent, current)), state): ((Atom, (Atom, i64, i64)), (i64, i64)) =
            result.decode()?;
        assert_eq!((error.as_str(), reason.as_str()), ("error", "stale_epoch"));
        assert_eq!((sent, current, state), (0, 1, (1, 14)));
    }
    Ok(())
}
```

Run `cargo test --locked --test lease_oracle`. Each assertion calls the same
compiled module on DREAM and stock OTP. Even if both runtimes agree, the
last assertion will catch a stale writer that changed the value to 99.

## Sweep fault schedules and upload the first failure

Give the simulator a zero-argument entry that checks what happens when two
clients retry with the same grant. First, the writer consults a filesystem
fault hook and reports a full disk. After the fault clears, either client
can win, but exactly one write must succeed. The probes use the
`LeaseGate` and `lease_gate` fixtures above.

The Elixir probe calls `:dreamvm_sim` directly because the simulator
supplies those functions at runtime. Stock `elixirc` cannot see them at
compile time, so `@compile` silences undefined-function warnings for that
module alone. To use `DreamVM.Sim` instead, [load its wrapper bytecode](../testing-and-sim/02-deterministic-simulation.md#advance-virtual-time-from-inside-a-scenario).

<table>
<tr><th>Erlang: <code>fixtures/write_probe.erl</code></th><th>Elixir: <code>fixtures/write_probe.ex</code></th></tr>
<tr><td valign="top">

```erlang
-module(write_probe).
-export([run/0]).

run() ->
    Path = <<"/reports/daily">>,
    State = lease_gate:take(lease_gate:new(14)),
    Writer = spawn(fun() -> serve(Path, State) end),
    ok = dreamvm_sim:inject_fs_fault(node(), Path, enospc),
    Writer ! {self(), 42},
    receive {error, enospc} -> ok end,
    ok = dreamvm_sim:clear_fs_faults(),
    Caller = self(),
    spawn(fun() -> Writer ! {Caller, 42} end),
    spawn(fun() -> Writer ! {Caller, 99} end),
    A = receive ReplyA -> ReplyA end,
    B = receive ReplyB -> ReplyB end,
    Writer ! stop,
    case {A, B} of
        {ok, stale} -> ok;
        {stale, ok} -> ok;
        Other -> {error, {expected_one_commit, Other}}
    end.

serve(Path, State) ->
    receive
        {From, Value} ->
            case dreamvm_sim:check_fs_fault(Path) of
                ok ->
                    case lease_gate:commit(1, Value, State) of
                        {ok, Saved} ->
                            From ! ok,
                            serve(Path, lease_gate:take(Saved));
                        {{error, _}, _} ->
                            From ! stale, serve(Path, State)
                    end;
                Error -> From ! Error, serve(Path, State)
            end;
        stop -> ok
    end.
```

</td><td valign="top">

```elixir
defmodule WriteProbe do
  @compile {:no_warn_undefined, :dreamvm_sim}
  @report "/reports/daily"

  def run do
    state = LeaseGate.take(LeaseGate.new(14))
    writer = spawn(fn -> serve(@report, state) end)
    :ok = :dreamvm_sim.inject_fs_fault(node(), @report, :enospc)
    send(writer, {self(), 42})

    receive do
      {:error, :enospc} -> :ok
    end

    :ok = :dreamvm_sim.clear_fs_faults()
    caller = self()
    spawn(fn -> send(writer, {caller, 42}) end)
    spawn(fn -> send(writer, {caller, 99}) end)
    a = take_reply()
    b = take_reply()
    send(writer, :stop)

    case {a, b} do
      {:ok, :stale} -> :ok
      {:stale, :ok} -> :ok
      other -> {:error, {:expected_one_commit, other}}
    end
  end

  defp take_reply do
    receive do
      reply -> reply
    end
  end

  defp serve(path, state) do
    receive do
      {from, value} ->
        result = with :ok <- :dreamvm_sim.check_fs_fault(path),
                      do: LeaseGate.commit(1, value, state)
        case result do
          {:ok, saved} ->
            send(from, :ok)
            serve(path, LeaseGate.take(saved))
          {{:error, _}, _} ->
            send(from, :stale)
            serve(path, state)
          error ->
            send(from, error)
            serve(path, state)
        end
      :stop -> :ok
    end
  end
end
```

</td></tr>
</table>

Add `sweep` under the workflow's `jobs` key. For BEAM-only CI you can omit
the entire `oracle` job. This loop tries 100 consecutive seeds per entry
and uploads the first failing schedule.

```yaml
  sweep:
    runs-on: [self-hosted, linux, dreamvm-0.1]
    permissions:
      contents: read
    outputs:
      artifact: ${{ steps.save.outputs.artifact-id }}
    steps:
      - uses: actions/checkout@v4
      - uses: erlef/setup-beam@v1
        with:
          otp-version: "29.1.2"
          elixir-version: "1.20.5"
          version-type: strict
      - name: Compile the scenarios and their fixtures
        shell: bash
        run: |
          mkdir -p fixtures/ebin
          erlc -o fixtures/ebin fixtures/*.erl
          if compgen -G 'fixtures/*.ex' >/dev/null; then
            elixirc -o fixtures/ebin fixtures/*.ex
          fi
      - name: Sweep simulated writes
        id: sweep
        shell: bash
        run: |
          mkdir -p failures
          entries=(write_probe)
          if [[ -f fixtures/write_probe.ex ]]; then
            entries+=(Elixir.WriteProbe)
          fi
          for entry in "${entries[@]}"; do
            dreamvm test --sim --pa fixtures/ebin \
              --module "$entry" --function run \
              --nodes 1 --schedulers 2 \
              --seed 0x51A02026 --seeds 100 --max-turns 50000 \
              --out-reproducer "failures/$entry.sim.cbor" || exit 1
          done
      - name: Save failing schedule
        id: save
        if: failure() && steps.sweep.outcome == 'failure' && hashFiles('failures/*.sim.cbor') != ''
        uses: actions/upload-artifact@v4
        with:
          name: schedule-${{ github.sha }}
          path: failures/*.sim.cbor
```

A toolchain or setup error can fail the job before it produces an artifact.
On a multi-node sweep, `--chaos net,vfs` adds seeded network faults and
virtual filesystem faults under the simulated path prefix `/sim/data`.
The probe above explicitly faults `/reports/daily`. For a scenario where
a generated network partition can change who writes, use the
[three-node job lease example](../../../examples/12-deterministic-sim-and-chaos/README.md).

## Replay a counterexample before and after a fix

Download and extract the artifact from the failed run, then check out the
revision in its name with the same CLI and toolchain. The artifact records the
entry point, schedule, faults, and trace digest, while your checkout supplies
the compiled bytecode.

Save this as `verify-replay.sh`. With Bash and `jq` installed, run
`bash verify-replay.sh reproduced write_probe.sim.cbor` from the repository root,
using the actual extracted filename.

```bash
set -eu
expected=${1:?use reproduced or resolved}
artifact=${2:?supply the extracted .sim.cbor path}

mkdir -p fixtures/ebin
erlc -o fixtures/ebin fixtures/*.erl
if compgen -G 'fixtures/*.ex' >/dev/null; then
  elixirc -o fixtures/ebin fixtures/*.ex
fi
status=0
result=$(dreamvm test --sim --pa fixtures/ebin --replay "$artifact" --json) || status=$?
printf '%s\n' "$result"

case "$expected" in
  reproduced)
    test "$status" -eq 1
    jq -e '.outcome == "reproduced" and .bit_identical_digest == true' <<<"$result" ;;
  resolved)
    test "$status" -eq 0
    jq -e '.outcome == "resolved"' <<<"$result" ;;
  *) exit 2 ;;
esac
```

To verify the uploaded case in CI, commit the script and add this job
under `jobs`. It runs when the sweep fails and uploads a schedule.
Use a runner with Bash and `jq` on its path.

```yaml
  replay:
    needs: sweep
    if: failure() && needs.sweep.outputs.artifact != ''
    runs-on: [self-hosted, linux, dreamvm-0.1]
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@v4
      - uses: erlef/setup-beam@v1
        with:
          otp-version: "29.1.2"
          elixir-version: "1.20.5"
          version-type: strict
      - uses: actions/download-artifact@v4
        with:
          name: schedule-${{ github.sha }}
          path: failures
      - run: bash verify-replay.sh reproduced failures/*.sim.cbor
```

A matching digest confirms that both replay runs followed the recorded trace.
Once you fix the bug, re-run the script with `resolved` and the same artifact;
when both replays pass, run the wider seed sweep to check schedules beyond that
one failure.
