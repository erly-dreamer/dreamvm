//! Differential test for the `dreamvm run` result printer vs OTP 29.0.1.
//!
//! ## The gap this locks down
//!
//! `dreamvm run <mod> <mfa>` prints the returned term. It used to route through
//! `dreamvm_term`'s flat `Display`, which is byte-faithful to OTP's `~p` term
//! *grammar* but always single-line. Bare
//! `erl -noshell -eval 'io:format("~p~n",[T])'` runs the term through
//! `io_lib_pretty`, which line-*wraps* any term wider than the 80-column print
//! width and indents the nested structure -- so a wide result was not
//! byte-comparable to `erl` without whitespace canonicalisation.
//!
//! The result printer now formats the term through the VM's own real
//! `io_lib:format("~p~n", [Result])` (the same OTP `io_lib_pretty.beam` bytecode
//! `dreamvm escript` drives, proven byte-faithful by
//! `dream_io_lib_pretty_wrap_diff.rs`). This battery proves `dreamvm run` stdout
//! is now byte-identical to `erl` across the wrapping cases -- wide lists /
//! tuples / maps, nested structures, stacktrace-shaped terms, improper tails,
//! printable binaries -- while small terms stay on one line unchanged.
//!
//! ## Live OTP is the oracle
//!
//! The expected output is taken live from OTP 29.0.1; DREAM must match it
//! byte-for-byte. The fixture is compiled once with the pinned `erlc`. Skips
//! (does not fail) when the pinned OTP is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The fixture module: each 0-arity export returns a term whose `~p` rendering
/// we compare. Mix of wide (wraps) and small (stays one line) shapes; every case
/// avoids atom-keyed maps, whose print order is OTP's per-run atom-table-index
/// order and has no portable oracle (a pinned known-divergence). Integer-keyed
/// maps (term order == storage order) are safe.
const FIXTURE_SRC: &str = r#"-module(run_pretty_probe).
-export([wide_list/0, wide_tuple/0, stack/0, wide_map/0, nested_lists/0,
         improper_and_bin/0, deep_map/0, quoted_atoms/0, floats/0,
         small_tuple/0, scalar_atom/0, scalar_int/0, short_string/0,
         long_string/0, empty_containers/0]).

wide_list() -> lists:seq(1, 40).
wide_tuple() -> list_to_tuple(lists:seq(1, 50)).
stack() ->
    [{my_module,my_function,[arg1,arg2,{tuple,arg,here}],
      [{file,"src/my_module.erl"},{line,142}]},
     {gen_server,handle_call,3,[{file,"gen_server.erl"},{line,1234}]},
     {proc_lib,init_p_do_apply,3,[{file,"proc_lib.erl"},{line,240}]}].
wide_map() -> {outer, #{1 => a, 2 => b, 3 => c}, lists:seq(1, 30)}.
nested_lists() -> [[[[[[1,2,3],[4,5,6]],[[7,8,9],[10,11,12]]]]]].
improper_and_bin() ->
    {outer,
     [{a,[1,2,3]},{b,"string value here"},{c,{nested,tuple,structure}}],
     <<"binary data">>,
     [improper|tail]}.
deep_map() ->
    #{outer => #{inner => #{deep => lists:seq(1, 20)}}}.
quoted_atoms() -> ['Weird Atom', normal, 'has-dash', ok, 'end'].
floats() -> [1.0, 2.5, 3.333333333, -0.001, 1.0e10].
small_tuple() -> {ok, [1,2,3]}.
scalar_atom() -> hello.
scalar_int() -> -12345.
short_string() -> "a short string".
long_string() -> lists:duplicate(120, $x).
empty_containers() -> {[], #{}, {}}.
"#;

const CASES: &[&str] = &[
    "wide_list",
    "wide_tuple",
    "stack",
    "wide_map",
    "nested_lists",
    "improper_and_bin",
    "deep_map",
    "quoted_atoms",
    "floats",
    "small_tuple",
    "scalar_atom",
    "scalar_int",
    "short_string",
    "long_string",
    "empty_containers",
];

/// `dreamvm run` renders every result byte-identically to
/// `erl -noshell -eval 'io:format("~p~n",[run_pretty_probe:F()])'`, wrapping wide
/// terms via the real `io_lib_pretty` and keeping small terms on one line.
#[test]
fn dream_run_result_pretty_print_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_run_result_pretty_print_matches_otp requires mise OTP 29.0.1");
        return;
    };

    // Compile the fixture with the pinned erlc into a temp dir.
    let dir = std::env::temp_dir().join(format!(
        "dream-run-pretty-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let src = dir.join("run_pretty_probe.erl");
    std::fs::write(&src, FIXTURE_SRC).expect("write fixture source");

    let erlc = Command::new(otp_bin(&otp_root, "erlc"))
        .current_dir(&dir)
        .arg("run_pretty_probe.erl")
        .output()
        .expect("spawn erlc");
    assert!(
        erlc.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&erlc.stderr)
    );
    let beam = dir.join("run_pretty_probe.beam");
    assert!(beam.exists(), "erlc produced no .beam");

    for case in CASES {
        // OTP oracle: render the term exactly as `io:format("~p~n", [T])`.
        let eval = format!("io:format(\"~p~n\",[run_pretty_probe:{case}()])");
        let otp = Command::new(otp_bin(&otp_root, "erl"))
            .current_dir(&dir)
            .args(["-noshell", "-pa", ".", "-eval", &eval, "-s", "init", "stop"])
            .output()
            .expect("spawn erl oracle");
        let otp_out = String::from_utf8_lossy(&otp.stdout).into_owned();

        // DREAM: `dreamvm run <beam> run_pretty_probe:<case>/0`.
        let dream = Command::new(dream_bin())
            .current_dir(&dir)
            .args([
                "run",
                beam.to_str().unwrap(),
                &format!("run_pretty_probe:{case}/0"),
            ])
            .env("RUST_LOG", "off")
            .output()
            .expect("spawn dreamvm run");
        let dream_out = String::from_utf8_lossy(&dream.stdout).into_owned();

        assert_eq!(
            dream_out, otp_out,
            "case {case}: `dreamvm run` result pretty-print diverged from OTP 29.0.1\n\
             DREAM:\n{dream_out}\n--- OTP:\n{otp_out}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
