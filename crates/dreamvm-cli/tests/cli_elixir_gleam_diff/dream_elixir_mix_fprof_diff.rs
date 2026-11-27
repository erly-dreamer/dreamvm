//! Differential `Mix.Tasks.Profile.Fprof` qualification against pinned Elixir and OTP.
//!
//! Qualifies all 9 test cases of upstream `Mix.Tasks.Profile.FprofTest`:
//! - `.profile/2` return value
//! - warmup output and `--no-warmup` suppression
//! - evaluated expression profiling (`-e`)
//! - script profiling from a file
//! - caller expansion (`--callers`)
//! - process expansion (`--details`)
//! - sort options (`--sort acc`, `--sort own`)
//! - error handling on missing files/directories
//! - trace-to-file profiling (`--trace-to-file`)

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::process::Command;
use std::time::Duration;

const BATTERY: &str = r#"
[base | _] = System.argv()
File.cd!(base)

Application.ensure_all_started(:mix)
Application.ensure_all_started(:ex_unit)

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
    expr = "spawn(fn -> Process.sleep(:infinity) end); Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)"
    out_details = capture_io(fn -> Fprof.run(["-e", expr, "--details"]) end)
    pid = :erlang.pid_to_list(self())
    has_pid = Regex.match?(~r/#{pid}\s+\d+\s+\d+\.\d{3}/, out_details)
    has_spawned = Regex.match?(~r/spawned by #{pid}/, out_details)
    has_apply = Regex.match?(~r/as :erlang\.apply/, out_details)
    has_initial = Regex.match?(~r/initial calls:/, out_details)
    no_neg_details = not Regex.match?(~r/-\d+\.\d{3}/, out_details)
    IO.puts("6. details => #{inspect({has_pid, has_spawned, has_apply, has_initial, no_neg_details})}")

    # 7. sort options
    expr = "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)"
    out_acc = capture_io(fn -> Fprof.run(["-e", expr, "--sort", "acc"]) end)
    out_own = capture_io(fn -> Fprof.run(["-e", expr, "--sort", "own"]) end)
    has_acc = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_acc)
    has_own = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_own)
    no_neg_acc = not Regex.match?(~r/-\d+\.\d{3}/, out_acc)
    no_neg_own = not Regex.match?(~r/-\d+\.\d{3}/, out_own)
    IO.puts("7. sort options => #{inspect({has_acc, has_own, no_neg_acc, no_neg_own})}")

    # 8. errors on missing files
    err_r = try do capture_io(fn -> Fprof.run(["-r", "non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    err_pr = try do capture_io(fn -> Fprof.run(["-pr", "non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    err_file = try do capture_io(fn -> Fprof.run(["non-existent"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    File.mkdir_p!("lib")
    err_dir = try do capture_io(fn -> Fprof.run(["lib"]) end); :no_error rescue e in [Mix.Error] -> e.message end
    msg = "No files matched pattern \"non-existent\" given to --require"
    errs_ok = (err_r == msg and err_pr == msg and err_file == "No such file: non-existent" and err_dir == "No such file: lib")
    IO.puts("8. missing files => #{inspect(errs_ok)}")

    # 9. writes traces to file
    out_trace = capture_io(fn -> Fprof.run(["-e", "Enum.each(1..5, fn(_) -> MapSet.new(1..3) end)", "--trace-to-file"]) end)
    has_trace = Regex.match?(~r/MapSet\.new\/1\s+5\s+\d+\.\d{3}\s+\d+\.\d{3}/, out_trace)
    no_neg_trace = not Regex.match?(~r/-\d+\.\d{3}/, out_trace)
    IO.puts("9. trace to file => #{inspect({has_trace, no_neg_trace})}")
  end
end

Suite.run()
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
        actual.stdout, reference.stdout,
        "DREAM Elixir Mix.Tasks.Profile.Fprof output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
