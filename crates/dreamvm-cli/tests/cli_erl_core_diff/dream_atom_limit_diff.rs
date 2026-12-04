//! Differential: the `+t` atom-table limit, DREAM vs pinned OTP.
//!
//! OTP validates `+t` in `erl_init.c` (`MIN_ATOM_TABLE_SIZE..=MAX_ATOM_TABLE_SIZE`)
//! and reports it as `atom_limit`. The index table behind it (`index_put_entry` in
//! `index.c`) grows in 1024-entry pages and checks the limit only when it needs a
//! new page, so `+t 20000` holds 20480 atoms. Creating one more makes OTP call
//! `erts_exit`, which prints `no more index entries in atom_tab (max=20000)` and
//! stops the emulator with status 1.
//!
//! DREAM deliberately enforces the exact `+t` limit without ERTS's `index.c`
//! 1024-entry page rounding (`20000` vs OTP's `20480`) and keeps running once the
//! table is full (see the intentional deviations in
//! `docs/reference/otp-parity-gaps.md`): the creating process gets a catchable
//! `error:system_limit`, code loading reports `{error, system_limit}`, and atoms
//! that already exist keep resolving. The probe proves each VM fills to its exact
//! table capacity, that OTP still aborts at the next atom, and what DREAM does from
//! that point on.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::Path;
use std::process::{Command, Output};

const PROBE: &str = "dream_atom_limit_probe";
const PAYLOAD: &str = "dream_atom_limit_payload";

const PROBE_SRC: &str = r#"-module(dream_atom_limit_probe).
-export([main/1, limit/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

attempt(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        Class:Reason -> {Class, Reason}
    end.

name(N) -> "dream_atom_limit_" ++ integer_to_list(N).

fill(N, Stop) ->
    case erlang:system_info(atom_count) >= Stop of
        true -> N;
        false -> _ = list_to_atom(name(N)), fill(N + 1, Stop)
    end.

step(N) ->
    _ = list_to_atom(name(N)),
    line("count", erlang:system_info(atom_count)),
    N + 1.

limit() ->
    line("atom_limit", erlang:system_info(atom_limit)),
    halt(0).

%% `Payload` is a .beam whose module name the probe already names here, but whose
%% other atoms appear nowhere else.
main([Payload, CapStr]) ->
    Limit = erlang:system_info(atom_limit),
    line("atom_limit", Limit),
    {ok, Beam} = file:read_file(Payload),
    Capacity = list_to_integer(CapStr),
    Next = step(step(step(fill(0, Capacity - 3)))),
    line("count_is_capacity", erlang:system_info(atom_count) =:= Capacity),
    %% OTP's emulator stops here; DREAM raises system_limit and keeps running.
    line("list_to_atom", attempt(fun() -> list_to_atom(name(Next)) end)),
    line("binary_to_atom/1", attempt(fun() -> binary_to_atom(id(<<"dream_atom_limit_b1">>)) end)),
    line("binary_to_atom/2", attempt(fun() -> binary_to_atom(id(<<"dream_atom_limit_b2">>), latin1) end)),
    line("binary_to_term", attempt(fun() -> binary_to_term(id(<<131, 119, 6, "fresh!">>)) end)),
    line("load_binary", attempt(fun() -> code:load_binary(dream_atom_limit_payload, Payload, Beam) end)),
    line("existing_list_to_atom", attempt(fun() -> list_to_atom(name(0)) end)),
    line("existing_binary_to_term", attempt(fun() -> binary_to_term(term_to_binary(ok)) end)),
    line("list_to_existing_atom", attempt(fun() -> list_to_existing_atom(name(Next)) end)),
    line("count_unchanged", erlang:system_info(atom_count) =:= Capacity),
    Self = self(),
    spawn(fun() -> Self ! {alive, self()} end),
    line("spawn_after", receive {alive, Pid} when is_pid(Pid) -> alive after 1000 -> timeout end),
    halt(0).
"#;

const PAYLOAD_SRC: &str = r#"-module(dream_atom_limit_payload).
-export([dream_atom_limit_payload_fresh/0]).
dream_atom_limit_payload_fresh() -> dream_atom_limit_payload_value.
"#;

fn command(
    binary: &Path,
    dream: bool,
    otp_root: &Path,
    dir: &Path,
    flags: &[&str],
    eval: &str,
) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(flags)
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", eval])
        .current_dir(dir)
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> (Output, String) {
    let output = command.output().expect("run atom-limit probe");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    (output, text)
}

#[test]
fn creating_atoms_past_the_atom_limit_matches_pinned_otp_up_to_the_documented_deviation() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("atom-limit");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(PROBE, PROBE_SRC), (PAYLOAD, PAYLOAD_SRC)],
    );
    let payload = dir.join(format!("{PAYLOAD}.beam"));
    let otp_eval = format!("{PROBE}:main([\"{}\", \"20480\"]).", payload.display());
    let dream_eval = format!("{PROBE}:main([\"{}\", \"20000\"]).", payload.display());
    let flags = ["+t", "20000"];
    let otp_filled = [
        "atom_limit -> 20000",
        "count -> 20478",
        "count -> 20479",
        "count -> 20480",
        "count_is_capacity -> true",
    ]
    .join("\n");
    let dream_filled = [
        "atom_limit -> 20000",
        "count -> 19998",
        "count -> 19999",
        "count -> 20000",
        "count_is_capacity -> true",
    ]
    .join("\n");

    let (oracle_out, oracle) = run(command(
        &otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        &flags,
        &otp_eval,
    ));
    assert_eq!(
        support::verdicts(&oracle, " -> "),
        otp_filled,
        "OTP fills the page-rounded capacity and stops at the next atom\n{oracle}"
    );
    assert_eq!(
        oracle_out.status.code(),
        Some(1),
        "OTP exit status\n{oracle}"
    );
    assert!(
        String::from_utf8_lossy(&oracle_out.stderr)
            .contains("no more index entries in atom_tab (max=20000)"),
        "OTP still aborts the emulator from index_put_entry\n{oracle}"
    );

    let (dream_out, dream) = run(command(
        &support::dream_bin(),
        true,
        &otp_root,
        &dir,
        &flags,
        &dream_eval,
    ));
    assert!(
        dream_out.status.success(),
        "DREAM must keep running\n{dream}"
    );
    let survived = [
        "list_to_atom -> {error,system_limit}",
        "binary_to_atom/1 -> {error,system_limit}",
        "binary_to_atom/2 -> {error,system_limit}",
        "binary_to_term -> {error,system_limit}",
        "load_binary -> {ok,{error,system_limit}}",
        "existing_list_to_atom -> {ok,dream_atom_limit_0}",
        "existing_binary_to_term -> {ok,ok}",
        "list_to_existing_atom -> {error,badarg}",
        "count_unchanged -> true",
        "spawn_after -> alive",
    ]
    .join("\n");
    assert_eq!(
        support::verdicts(&dream, " -> "),
        format!("{dream_filled}\n{survived}"),
        "DREAM must fill its exact +t capacity, then raise system_limit and stay up\n{dream}"
    );
}

#[test]
fn atom_limit_flag_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("atom-limit-flag");
    // This readback only evaluates probe:limit/0, which touches no payload.
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(PROBE, PROBE_SRC)],
    );
    let eval = format!("{PROBE}:limit().");
    for (requested, reported) in [
        (None, "1048576"),
        (Some("20000"), "20000"),
        (Some("2147483647"), "2147483647"),
    ] {
        let flags: Vec<&str> = requested.map_or_else(Vec::new, |n| vec!["+t", n]);
        let expected = format!("atom_limit -> {reported}");
        let (_, oracle) = run(command(
            &otp_root.join("bin").join("erl"),
            false,
            &otp_root,
            &dir,
            &flags,
            &eval,
        ));
        assert_eq!(
            support::verdicts(&oracle, " -> "),
            expected,
            "OTP drifted for {flags:?}"
        );
        let (_, dream) = run(command(
            &support::dream_bin(),
            true,
            &otp_root,
            &dir,
            &flags,
            &eval,
        ));
        assert_eq!(
            support::verdicts(&dream, " -> "),
            expected,
            "DREAM for {flags:?}:\n{dream}"
        );
    }
    for invalid in ["8191", "2147483648"] {
        let flags = ["+t", invalid];
        let (oracle, oracle_text) = run(command(
            &otp_root.join("bin").join("erl"),
            false,
            &otp_root,
            &dir,
            &flags,
            &eval,
        ));
        assert!(
            !oracle.status.success()
                && oracle_text.contains(&format!("bad atom table size {invalid}")),
            "OTP rejects +t {invalid}:\n{oracle_text}"
        );
        let (dream, dream_text) = run(command(
            &support::dream_bin(),
            true,
            &otp_root,
            &dir,
            &flags,
            &eval,
        ));
        assert!(
            dream.status.code() == oracle.status.code()
                && dream_text.contains(&format!("bad atom table size {invalid}")),
            "DREAM must refuse to start with +t {invalid} with erl's exit status:\n{dream_text}"
        );
    }
}
