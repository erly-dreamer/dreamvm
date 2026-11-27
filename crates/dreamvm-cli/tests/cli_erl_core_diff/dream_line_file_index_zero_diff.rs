//! Differential test: `Line` chunk wire index 0 (`LineFile::Source`) must
//! resolve to `{module}.erl` identically to OTP `beamfile_read_lines`
//! (`erts/emulator/beam/beam_file.c`) across `+deterministic +debug_info`
//! `Dbgi` chunks, header `-file(...)` + `{module}.erl` restores (both `Dbgi`
//! and `Abst`), and non-`.erl` `CInf` `{source, ...}` paths.

use std::process::Command;
use std::time::Duration;

use crate::support::{dream_bin, otp_root, run_bounded, scaled, tempdir, tool_bin};

const LINE_FILE_PROBE_SRC: &str = "\
-module(line_file_probe).
-export([first/1, second/1]).

first(X) ->
    1 div X.

-file(\"generated.ex\", 20).
second(X) ->
    1 div X.
";

const HEADER_RESTORE_DBGI_SRC: &str = "\
-module(header_restore_dbgi).
-export([first/1, second/1]).
-file(\"generated.ex\", 1).
first(X) ->
    1 div X.
-file(\"header_restore_dbgi.erl\", 20).
second(X) ->
    1 div X.
";

const HEADER_RESTORE_ABST_SRC: &str = "\
-module(header_restore_abst).
-export([first/1, second/1]).
-file(\"generated.ex\", 1).
first(X) ->
    1 div X.
-file(\"header_restore_abst.erl\", 20).
second(X) ->
    1 div X.
";

const CINF_EX_WIRE0_SRC: &str = "\
-module(cinf_ex_wire0).
-export([boom/1]).
boom(X) ->
    1 div X.
";

const EVAL_PROBE: &str = "\
Frame = fun(Mod, Fun) -> \
    try Mod:Fun(0) catch error:badarith:St -> \
        {Mod, Fun, 1, Loc} = lists:keyfind(Mod, 1, St), \
        {Mod, Fun, proplists:get_value(file, Loc), proplists:get_value(line, Loc)} \
    end \
end, \
Results = [ \
    Frame(line_file_probe, first), \
    Frame(line_file_probe, second), \
    Frame(header_restore_dbgi, first), \
    Frame(header_restore_dbgi, second), \
    Frame(header_restore_abst, first), \
    Frame(header_restore_abst, second), \
    Frame(cinf_ex_wire0, boom) \
], \
[io:format(\"LOC ~p:~p -> ~s:~p~n\", [M, F, File, Line]) || {M, F, File, Line} <- Results], \
halt(0).";

#[test]
fn dream_line_file_index_zero_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("line-file-index-zero");

    for (name, src) in [
        ("line_file_probe.erl", LINE_FILE_PROBE_SRC),
        ("header_restore_dbgi.erl", HEADER_RESTORE_DBGI_SRC),
        ("header_restore_abst.erl", HEADER_RESTORE_ABST_SRC),
        ("cinf_ex_wire0.erl", CINF_EX_WIRE0_SRC),
    ] {
        std::fs::write(dir.join(name), src).expect("write probe source");
    }

    let mut erlc_cmd = Command::new(tool_bin(&otp_root, "erlc"));
    erlc_cmd
        .current_dir(&dir)
        .args([
            "+deterministic",
            "+debug_info",
            "line_file_probe.erl",
            "header_restore_dbgi.erl",
            "header_restore_abst.erl",
            "cinf_ex_wire0.erl",
        ])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let erlc_run = run_bounded(erlc_cmd, Duration::from_secs(15));
    assert!(
        !erlc_run.timed_out && erlc_run.status.success(),
        "erlc failed: {}",
        erlc_run.combined()
    );

    // Rewrite `header_restore_abst.beam` to carry a legacy `Abst` chunk (no
    // `Dbgi`) and `cinf_ex_wire0.beam` to carry a non-`.erl` `CInf` host path
    // with an empty `Line` `fname_table`.
    let patch_eval = "\
        {ok, AbstSrcBin} = file:read_file(\"header_restore_abst.beam\"), \
        {ok, {header_restore_abst, [{abstract_code, AbstTerm}]}} = beam_lib:chunks(AbstSrcBin, [abstract_code]), \
        {ok, header_restore_abst, AbstChunks} = beam_lib:all_chunks(AbstSrcBin), \
        AbstChunks2 = [C || {Id, _} = C <- AbstChunks, Id =/= \"Dbgi\", Id =/= \"Abst\"] ++ [{\"Abst\", term_to_binary(AbstTerm)}], \
        {ok, AbstOut} = beam_lib:build_module(AbstChunks2), \
        ok = file:write_file(\"header_restore_abst.beam\", AbstOut), \
        {ok, CinfBin} = file:read_file(\"cinf_ex_wire0.beam\"), \
        {ok, cinf_ex_wire0, CinfChunks} = beam_lib:all_chunks(CinfBin), \
        NewCInf = term_to_binary([{version, \"8.5\"}, {source, \"/build/host/secret/probe.ex\"}, {options, []}]), \
        CinfChunks2 = [case Id of \"CInf\" -> {\"CInf\", NewCInf}; _ -> C end || {Id, _} = C <- CinfChunks, Id =/= \"Dbgi\"], \
        {ok, CinfOut} = beam_lib:build_module(CinfChunks2), \
        ok = file:write_file(\"cinf_ex_wire0.beam\", CinfOut), \
        halt(0).";
    let mut patch_cmd = Command::new(tool_bin(&otp_root, "erl"));
    patch_cmd
        .current_dir(&dir)
        .args(["-noshell", "-eval", patch_eval])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let patch_run = run_bounded(patch_cmd, Duration::from_secs(15));
    assert!(
        !patch_run.timed_out && patch_run.status.success(),
        "beam_lib patch failed: {}",
        patch_run.combined()
    );

    let mut otp_cmd = Command::new(tool_bin(&otp_root, "erl"));
    otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", EVAL_PROBE])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let otp_run = run_bounded(otp_cmd, Duration::from_secs(15));
    assert!(
        !otp_run.timed_out && otp_run.status.success(),
        "OTP probe failed: {}",
        otp_run.combined()
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .args(["erl", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", EVAL_PROBE])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream_run = run_bounded(dream_cmd, scaled(Duration::from_secs(8)));
    assert!(
        !dream_run.timed_out && dream_run.status.success(),
        "DREAM probe failed: {}",
        dream_run.combined()
    );

    let otp_locs: Vec<&str> = otp_run
        .stdout
        .lines()
        .filter(|l| l.starts_with("LOC "))
        .collect();
    let dream_locs: Vec<&str> = dream_run
        .stdout
        .lines()
        .filter(|l| l.starts_with("LOC "))
        .collect();

    assert_eq!(
        otp_locs,
        vec![
            "LOC line_file_probe:first -> line_file_probe.erl:5",
            "LOC line_file_probe:second -> generated.ex:22",
            "LOC header_restore_dbgi:first -> generated.ex:3",
            "LOC header_restore_dbgi:second -> header_restore_dbgi.erl:22",
            "LOC header_restore_abst:first -> generated.ex:3",
            "LOC header_restore_abst:second -> header_restore_abst.erl:22",
            "LOC cinf_ex_wire0:boom -> cinf_ex_wire0.erl:4",
        ],
        "OTP oracle drifted:\n{}",
        otp_run.combined()
    );
    assert_eq!(
        dream_locs,
        otp_locs,
        "DREAM Line wire-index-0 stacktraces diverged from OTP:\n=== DREAM ===\n{}\n=== OTP ===\n{}",
        dream_run.combined(),
        otp_run.combined()
    );
}
