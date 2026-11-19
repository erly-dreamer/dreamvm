#![forbid(unsafe_code)]

//! End-to-end differential verification for `dreamvm-cli` over `CoreVm` (`dreamvm-core-*`)
//! across both the bytecode interpreter (`DREAMVM_ENGINE=core-interp`) and Cranelift W^X JIT
//! (`DREAMVM_ENGINE=core-jit`) against stock OTP 29.0.5 and Elixir 1.20.3.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{
    Run, canonical_otp, dream_bin, elixir_root, erlc, run_bounded, tempdir, tool_bin,
    toolchains_path,
};

const WAVE4_PROBE_ERL: &str = r#"-module(wave4_probe).
-export([compute/2, cli_entry/1]).

compute(Base, List) ->
    Self = self(),
    Worker = spawn(fun() ->
        Acc = lists:foldl(fun(X, S) -> S + (X * X) + Base end, 0, List),
        Digest = binary:part(crypto:hash(sha256, integer_to_binary(Acc)), 0, 4),
        <<Tag:32/unsigned-big>> = Digest,
        Self ! {done, Acc, Tag rem 100000}
    end),
    true = is_pid(Worker),
    receive
        {done, Sum, HashMod} ->
            io:format("side_io=~p:~p~n", [Sum, HashMod]),
            {ok, Sum, HashMod}
    after 2000 ->
        timeout
    end.

cli_entry([A, B]) ->
    Plain = init:get_plain_arguments(),
    io:format("s_entry=~p:~p:plain=~p~n", [A, B, Plain]),
    erlang:halt(0).
"#;

const ERL_EVAL_PROBE: &str = "\
    Parent = self(), \
    Tab = ets:new(w4_cli_tab, [set, public]), \
    ets:insert(Tab, {k, 42}), \
    persistent_term:put({w4_cli, seed}, 100), \
    P = spawn(fun() -> \
        [{k, V}] = ets:lookup(Tab, k), \
        Seed = persistent_term:get({w4_cli, seed}), \
        Raw = <<\"wave4-core-cli-payload\">>, \
        true = (zlib:gunzip(zlib:gzip(Raw)) =:= Raw), \
        true = (iolist_to_binary(zstd:decompress(iolist_to_binary(zstd:compress(Raw)))) =:= Raw), \
        {match, [{6, 4}]} = re:run(Raw, <<\"core\">>), \
        <<H:16/unsigned-big, _/binary>> = crypto:hash(sha256, Raw), \
        Parent ! {ok, V + Seed, H} \
    end), \
    true = is_pid(P), \
    receive {ok, Total, H16} -> io:format(\"erl_eval=~p:~p~n\", [Total, H16]) after 2000 -> exit(timeout) end, \
    erlang:halt(0).";

const ELIXIR_EXPR_PROBE: &str = "\
    defmodule Wave4CliMod do \
      def transform(items) do \
        Enum.map(items, fn x -> x * x + 1 end) \
      end \
    end; \
    vals = Wave4CliMod.transform(Enum.to_list(1..8)); \
    task = Task.async(fn -> {Enum.sum(vals), Map.get(%{tag: \"ok\"}, :tag)} end); \
    {sum, tag} = Task.await(task); \
    matched = Regex.match?(~r/^wave4-[0-9]+$/, \"wave4-29\"); \
    IO.puts(\"ex_cli=#{sum}:#{tag}:#{matched}:#{Enum.join(System.argv(), \",\")}\")";

fn run_cmd(mut cmd: Command, secs: u64) -> Run {
    cmd.env("ERL_CRASH_DUMP", "/dev/null");
    let run = run_bounded(cmd, Duration::from_secs(secs));
    assert!(
        !run.timed_out,
        "command timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
        run.elapsed, run.stdout, run.stderr
    );
    run
}

fn compile_probe_beam(otp_root_dir: &Path, out_dir: &Path) -> std::path::PathBuf {
    let erlc_bin = tool_bin(otp_root_dir, "erlc");
    erlc(&erlc_bin, out_dir, &[("wave4_probe", WAVE4_PROBE_ERL)]);
    out_dir.join("wave4_probe.beam")
}

#[test]
fn wave4_cli_run_executes_compiled_beam_on_core_interp() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();
    let dir = tempdir("wave4-cli-run-interp");
    let beam_path = compile_probe_beam(otp_dir, &dir);

    let mut otp_cmd = Command::new(tool_bin(otp_dir, "erl"));
    otp_cmd.args([
        "-noshell",
        "-pa",
        &dir.to_string_lossy(),
        "-eval",
        "R = wave4_probe:compute(12, [3, 5, 7]), io:format(\"~p~n\", [R]), halt(0).",
    ]);
    let otp_run = run_cmd(otp_cmd, 15);
    assert_eq!(otp_run.code(), 0, "OTP failed: {}", otp_run.stderr);

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("DREAMVM_ENGINE", "core-interp")
        .env("DREAM_OTP_ROOT", otp_dir)
        .args([
            "run",
            &beam_path.to_string_lossy(),
            "wave4_probe:compute/2",
            "12",
            "[3,5,7]",
        ]);
    let dream_run = run_cmd(dream_cmd, 20);
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm run failed: {}",
        dream_run.stderr
    );
    assert_eq!(dream_run.stdout, otp_run.stdout);
}

#[test]
fn wave4_cli_run_executes_compiled_beam_on_core_jit() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();
    let dir = tempdir("wave4-cli-run-jit");
    let _beam_path = compile_probe_beam(otp_dir, &dir);

    let mut otp_cmd = Command::new(tool_bin(otp_dir, "erl"));
    otp_cmd.args([
        "-noshell",
        "-pa",
        &dir.to_string_lossy(),
        "-eval",
        "R = wave4_probe:compute(12, [3, 5, 7]), io:format(\"~p~n\", [R]), halt(0).",
    ]);
    let otp_run = run_cmd(otp_cmd, 15);
    assert_eq!(otp_run.code(), 0, "OTP failed: {}", otp_run.stderr);

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("DREAMVM_ENGINE", "core-jit")
        .env("DREAM_OTP_ROOT", otp_dir)
        .args([
            "run",
            "wave4_probe",
            "wave4_probe:compute/2",
            "12",
            "[3,5,7]",
            "--pa",
            &dir.to_string_lossy(),
        ]);
    let dream_run = run_cmd(dream_cmd, 25);
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm run (core-jit) failed: {}",
        dream_run.stderr
    );
    assert_eq!(dream_run.stdout, otp_run.stdout);
}

#[test]
fn wave4_cli_erl_noshell_eval_matches_otp29_on_core_interp() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();

    let mut otp_cmd = Command::new(tool_bin(otp_dir, "erl"));
    otp_cmd.args(["-noshell", "-eval", ERL_EVAL_PROBE]);
    let otp_run = run_cmd(otp_cmd, 15);
    assert_eq!(otp_run.code(), 0, "OTP erl failed: {}", otp_run.stderr);

    for engine in ["core-interp", "core-jit"] {
        let mut dream_cmd = Command::new(dream_bin());
        dream_cmd
            .env("DREAMVM_ENGINE", engine)
            .env("DREAM_OTP_ROOT", otp_dir)
            .args(["erl", "--", "-noshell", "-eval", ERL_EVAL_PROBE]);
        let dream_run = run_cmd(dream_cmd, 20);
        assert_eq!(
            dream_run.code(),
            0,
            "dreamvm erl ({engine}) failed: {}",
            dream_run.stderr
        );
        assert_eq!(dream_run.stdout, otp_run.stdout, "engine={engine}");
    }
}

#[test]
fn wave4_cli_erl_noshell_eval_and_s_flag_match_otp29_on_core_jit() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();
    let dir = tempdir("wave4-cli-erl-jit");
    let _beam_path = compile_probe_beam(otp_dir, &dir);

    let mut otp_cmd = Command::new(tool_bin(otp_dir, "erl"));
    otp_cmd.args([
        "-noshell",
        "-pa",
        &dir.to_string_lossy(),
        "-eval",
        "io:format(\"pre=1~n\").",
        "-s",
        "wave4_probe",
        "cli_entry",
        "alpha",
        "beta",
        "-extra",
        "--flag",
        "plain_val",
    ]);
    let otp_run = run_cmd(otp_cmd, 15);
    assert_eq!(otp_run.code(), 0, "OTP erl -s failed: {}", otp_run.stderr);

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("DREAMVM_ENGINE", "core-jit")
        .env("DREAM_OTP_ROOT", otp_dir)
        .args([
            "erl",
            "--",
            "-noshell",
            "-pa",
            &dir.to_string_lossy(),
            "-eval",
            "io:format(\"pre=1~n\").",
            "-s",
            "wave4_probe",
            "cli_entry",
            "alpha",
            "beta",
            "-extra",
            "--flag",
            "plain_val",
        ]);
    let dream_run = run_cmd(dream_cmd, 25);
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm erl (core-jit) failed: {}",
        dream_run.stderr
    );
    assert_eq!(dream_run.stdout, otp_run.stdout);
}

#[test]
fn wave4_cli_elixir_boots_and_compiles_defmodule_on_core_interp() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();
    let ex_dir = elixir_root().expect("pinned Elixir 1.20.3 required");
    let path_env = toolchains_path(&[otp_dir, &ex_dir]);

    let mut stock_cmd = Command::new(tool_bin(&ex_dir, "elixir"));
    stock_cmd
        .env("PATH", &path_env)
        .args(["-e", ELIXIR_EXPR_PROBE, "--", "arg1", "arg2"]);
    let stock_run = run_cmd(stock_cmd, 20);
    assert_eq!(
        stock_run.code(),
        0,
        "stock elixir failed: {}",
        stock_run.stderr
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("PATH", &path_env)
        .env("DREAMVM_ENGINE", "core-interp")
        .env("DREAM_OTP_ROOT", otp_dir)
        .env("DREAM_ELIXIR_ROOT", &ex_dir)
        .args(["elixir", "-e", ELIXIR_EXPR_PROBE, "--", "arg1", "arg2"]);
    let dream_run = run_cmd(dream_cmd, 25);
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm elixir (core-interp) failed:\nstdout: {}\nstderr: {}",
        dream_run.stdout,
        dream_run.stderr
    );
    assert_eq!(dream_run.stdout, stock_run.stdout);
}

#[test]
fn wave4_cli_elixir_script_executes_on_core_jit() {
    let otp = canonical_otp().expect("pinned OTP 29.0.5 required");
    let otp_dir = otp.root();
    let ex_dir = elixir_root().expect("pinned Elixir 1.20.3 required");
    let path_env = toolchains_path(&[otp_dir, &ex_dir]);

    let dir = tempdir("wave4-cli-elixir-jit");
    let script_path = dir.join("script.exs");
    std::fs::write(&script_path, ELIXIR_EXPR_PROBE).expect("write script.exs");

    let mut stock_cmd = Command::new(tool_bin(&ex_dir, "elixir"));
    stock_cmd
        .env("PATH", &path_env)
        .arg(&script_path)
        .args(["jit_a", "jit_b"]);
    let stock_run = run_cmd(stock_cmd, 20);
    assert_eq!(
        stock_run.code(),
        0,
        "stock elixir script failed: {}",
        stock_run.stderr
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("PATH", &path_env)
        .env("DREAMVM_ENGINE", "core-jit")
        .env("DREAM_OTP_ROOT", otp_dir)
        .env("DREAM_ELIXIR_ROOT", &ex_dir)
        .arg("elixir")
        .arg(&script_path)
        .args(["jit_a", "jit_b"]);
    let dream_run = run_cmd(dream_cmd, 30);
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm elixir (core-jit) failed:\nstdout: {}\nstderr: {}",
        dream_run.stdout,
        dream_run.stderr
    );
    assert_eq!(dream_run.stdout, stock_run.stdout);
}
