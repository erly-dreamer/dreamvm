//! Differential `Mix.Tasks.Profile.Fprof` qualification against pinned Elixir and OTP.
//!
//! Qualifies all 9 test cases of upstream `Mix.Tasks.Profile.FprofTest`:
//! - `.profile/2` return value
//! - warmup output and `--no-warmup` suppression
//! - evaluated expression profiling (`-e`)
//! - script profiling from a file
//! - caller expansion (`--callers`)
//! - process expansion (`--details`)
//! - sort options (`--sort acc`, `--sort own`), by the order of the rows
//! - error handling on missing files/directories
//! - trace-to-file profiling (`--trace-to-file`), observing the trace file

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::process::Command;
use std::time::Duration;

const BATTERY: &str = r#"
[base | _] = System.argv()
File.cd!(base)

{:ok, _} = Application.ensure_all_started(:mix)
{:ok, _} = Application.ensure_all_started(:ex_unit)

# `outer/1` has the larger accumulated time, `inner/1` the larger own time.
defmodule Sort do
  def outer(n), do: inner(n) + 1
  def inner(n), do: Enum.reduce(1..n, 0, fn i, acc -> acc + rem(i, 7) end)
end

defmodule Suite do
  alias Mix.Tasks.Profile.Fprof
  import ExUnit.CaptureIO

  def run do
    # 1. return value
    _ = capture_io(fn -> 42 = Fprof.profile(fn -> 42 end) end)
    IO.puts("1. return value => :ok")

    # 2. warmup
    out_warmup = capture_io(fn -> Fprof.run(["-e", "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)"]) end)
    out_no_warmup = capture_io(fn -> Fprof.run(["-e", "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)", "--no-warmup"]) end)
    has_warmup = String.contains?(out_warmup, "Warmup...")
    no_warmup = not String.contains?(out_no_warmup, "Warmup...")
    IO.puts("2. warmup => #{inspect({has_warmup, no_warmup})}")

    # 3. evaluated expression
    out_eval = out_warmup
    [_, count] = Regex.run(~r/MapSet\.new\/1\s+(\d+)/, out_eval)
    has_timing = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_eval)
    no_neg = not Regex.match?(~r/-\d+\.\d{3}/, out_eval)
    IO.puts("3. eval expr => #{inspect({count, has_timing, no_neg})}")

    # 4. script
    script = "profile_script.ex"
    File.write!(script, "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)\n")
    out_script = capture_io(fn -> Fprof.run([script]) end)
    [_, count_script] = Regex.run(~r/MapSet\.new\/1\s+(\d+)/, out_script)
    has_timing_script = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_script)
    no_neg_script = not Regex.match?(~r/-\d+\.\d{3}/, out_script)
    IO.puts("4. script => #{inspect({count_script, has_timing_script, no_neg_script})}")

    # 5. callers
    out_callers = capture_io(fn -> Fprof.run(["-e", "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)", "--callers"]) end)
    has_callers = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}\s+<--/, out_callers)
    no_neg_callers = not Regex.match?(~r/-\d+\.\d{3}/, out_callers)
    IO.puts("5. callers => #{inspect({has_callers, no_neg_callers})}")

    # 6. processes (--details)
    Process.register(self(), :fprof_harness)
    expr = "send(:fprof_harness, {:sleeper, spawn(fn -> Process.sleep(:infinity) end)}); Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)"
    out_details = capture_io(fn -> Fprof.run(["-e", expr, "--details"]) end)
    retire_sleepers()
    pid = Regex.escape(to_string(:erlang.pid_to_list(self())))
    has_pid = Regex.match?(~r/#{pid}\s+\d+\s+\d+\.\d{3}/, out_details)
    has_spawned = Regex.match?(~r/spawned by #{pid}/, out_details)
    has_apply = Regex.match?(~r/as :erlang\.apply/, out_details)
    has_initial = Regex.match?(~r/initial calls:/, out_details)
    no_neg_details = not Regex.match?(~r/-\d+\.\d{3}/, out_details)
    IO.puts("6. details => #{inspect({has_pid, has_spawned, has_apply, has_initial, no_neg_details})}")

    # 7. sort options: the accumulated and own rankings differ for Sort
    expr = "Sort.outer(20000)"
    out_acc = capture_io(fn -> Fprof.run(["-e", expr, "--sort", "acc"]) end)
    out_own = capture_io(fn -> Fprof.run(["-e", expr, "--sort", "own"]) end)
    no_neg_acc = not Regex.match?(~r/-\d+\.\d{3}/, out_acc)
    no_neg_own = not Regex.match?(~r/-\d+\.\d{3}/, out_own)
    IO.puts("7. sort options => #{inspect({first_row(out_acc), first_row(out_own), no_neg_acc, no_neg_own})}")

    # 8. errors on missing files
    err_r = try do capture_io(fn -> Fprof.run(["-r", "non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    err_pr = try do capture_io(fn -> Fprof.run(["-pr", "non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    err_file = try do capture_io(fn -> Fprof.run(["non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    File.mkdir_p!("lib")
    err_dir = try do capture_io(fn -> Fprof.run(["lib"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    msg = "No files matched pattern \"non-existent\" given to --require"
    errs = {err_r == msg, err_pr == msg, err_file == "No such file: non-existent", err_dir == "No such file: lib"}
    IO.puts("8. missing files => #{inspect(errs)}")

    # 9. writes traces to a file, which exists during the run and is removed after it
    tmp = Path.join(File.cwd!(), "trace_tmp")
    File.mkdir_p!(tmp)
    System.put_env("TMPDIR", tmp)
    trace_files = fn -> tmp |> File.ls!() |> Enum.filter(&String.starts_with?(&1, "fprof_trace_")) end
    expr = "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end); :persistent_term.put(:fprof_trace_seen, length(File.ls!(System.tmp_dir!())))"
    out_trace = capture_io(fn -> Fprof.run(["-e", expr, "--trace-to-file", "--no-warmup"]) end)
    seen_during = :persistent_term.get(:fprof_trace_seen) == 1
    has_trace = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_trace)
    no_neg_trace = not Regex.match?(~r/-\d+\.\d{3}/, out_trace)
    IO.puts("9. trace to file => #{inspect({seen_during, trace_files.() == [], has_trace, no_neg_trace})}")
  end

  # Which of `Sort`'s two functions is listed first in a report.
  defp first_row(output) do
    [{o, _}, {i, _}] = [:binary.match(output, "Sort.outer/1"), :binary.match(output, "Sort.inner/1")]
    if o < i, do: :outer, else: :inner
  end

  defp retire_sleepers do
    receive do
      {:sleeper, pid} -> Process.exit(pid, :kill); retire_sleepers()
    after
      0 -> :ok
    end
  end
end

Suite.run()
"#;

/// What the pinned reference prints: every case reports its own positive
/// results, so agreement between the engines cannot hide a shared failure.
const EXPECTED: &str = r#"1. return value => :ok
2. warmup => {true, true}
3. eval expr => {"5", true, true}
4. script => {"5", true, true}
5. callers => {true, true}
6. details => {true, true, true, true, true}
7. sort options => {:outer, :inner, true, true}
8. missing files => {true, true, true, true}
9. trace to file => {true, true, true, true}
"#;

fn run_elixir_probe(cmd: Command) -> support::Run {
    support::run_bounded(cmd, Duration::from_secs(80))
}

#[test]
fn dream_elixir_mix_fprof_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let script = support::tempfile("elixir-mix-fprof", ".exs", BATTERY);

    let otp_scratch = support::tempdir("mix-fprof-otp");
    let dream_scratch = support::tempdir("mix-fprof-dream");

    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script)
        .arg(&otp_scratch)
        .env("PATH", support::toolchains_path(&[&otp_root, &elixir_root]))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_elixir_probe(sys);
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code(),
        0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("elixir")
        .arg(&script)
        .arg(&dream_scratch)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_elixir_probe(dream);
    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out after {:?}; stdout:\n{}\nstderr:\n{}",
        actual.elapsed, actual.stdout, actual.stderr
    );
    assert_eq!(
        actual.code(),
        0,
        "dreamvm elixir stderr:\n{}",
        actual.stderr
    );

    assert_eq!(
        reference.stdout, EXPECTED,
        "the pinned reference no longer reports the expected results"
    );
    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM Elixir Mix.Tasks.Profile.Fprof output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
