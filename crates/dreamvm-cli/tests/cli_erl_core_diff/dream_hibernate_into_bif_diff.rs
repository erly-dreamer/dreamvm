//! Differential: `erlang:hibernate(M, F, A)` where `M:F/A` is a BIF, DREAM vs
//! the pinned OTP 29.
//!
//! OTP does not resolve the hibernate MFA at all. `hibernate_3`
//! (`erts/emulator/beam/bif.c`) validates the arguments, discards the stack,
//! and traps to `beam_run_process` with `arity = 3`, so the wake runs
//! `apply(M, F, A)` and finds exactly what `apply/3` finds -- BIFs included.
//!
//! DREAM has to resolve the resume point eagerly, because parking needs a
//! resume instruction pointer. Resolving it through the module table alone
//! consulted the wrong authority: for `erlang:error/1` it found the
//! `nif_error` stub inside a loaded `erlang.beam` and entered *that*, so the
//! process died on the spot with
//! `{undefined, [{erlang, nif_error, [undefined], _} | _]}` instead of parking.
//! With no `erlang.beam` in the table the same lookup missed entirely and
//! raised `undef` at the hibernate call.
//!
//! `ets_SUITE:evil_rename` hibernates 15 000 processes into
//! `erlang:error/1` precisely because it wants them ALIVE and parked while it
//! renames a table they hold fixed. A VM that kills them instead has removed
//! the thing the case measures.
//!
//! ## Signals reach a hibernating process before its resume function does
//!
//! `erts_hibernate` leaves the process purely message-driven, and OTP's
//! `erts_proc_sig_fetch` runs as the woken process is scheduled in -- BEFORE
//! `beam_run_process` applies the MFA. DREAM had no drain between the wake and
//! the first resumed instruction, so an untrappable `exit(Pid, kill)` merely
//! WOKE the target, which then ran its resume function to completion and died
//! with that function's reason plus a crash report. `ets_SUITE:evil_rename`
//! tears down its 30 000 fixers with exactly that call.
//!
//! Native process entries preserve the incoming normal-exit continuation.
//! The complete exit reason and stacktrace must match OTP for spawn and
//! hibernate. Loaded BEAM higher-order targets separately exercise callback
//! yield, collection, normal return and exception unwind through that entry.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_hibernate_bif_probe).
-export([main/0, ets_entries/0, ets_endpoint_entries/0, park/2]).

%% Announce, then hibernate into the requested MFA. The process must survive
%% the call: hibernate/3 parks, it does not run the target.
park(Parent, {M, F, A}) ->
    Parent ! {parked, self()},
    erlang:hibernate(M, F, A).

%% Park one process on `MFA`, prove it is really parked, then wake it and
%% report how it left. `Tag` names the shape in the oracle line.
probe(MFA, Tag) ->
    Self = self(),
    P = spawn(fun() -> dream_hibernate_bif_probe:park(Self, MFA) end),
    receive {parked, P} -> ok after 5000 -> erlang:error({no_park, Tag}) end,
    receive after 200 -> ok end,
    Status = case erlang:process_info(P, status) of
                 {status, S} -> S;
                 undefined -> died_before_wake
             end,
    io:format("~s_status -> ~p~n", [Tag, Status]),
    Mon = erlang:monitor(process, P),
    P ! wake,
    Reason = receive {'DOWN', Mon, process, P, R} -> R after 5000 -> no_down end,
    %% io_lib_format's k modifier orders map keys on both engines. Compare
    %% complete exceptions without depending on its undefined default order.
    io:format("~s_exit -> ~kw~n", [Tag, Reason]).

%% Park one process on `MFA`, then SIGNAL it instead of waking it. An exit
%% signal must terminate a hibernating process with the signal's own reason:
%% its resume function is never entitled to run.
signal_probe(MFA, Signal, Tag) ->
    Self = self(),
    P = spawn(fun() -> dream_hibernate_bif_probe:park(Self, MFA) end),
    receive {parked, P} -> ok after 5000 -> erlang:error({no_park, Tag}) end,
    receive after 200 -> ok end,
    Mon = erlang:monitor(process, P),
    exit(P, Signal),
    Reason = receive {'DOWN', Mon, process, P, R} -> R after 5000 -> no_down end,
    io:format("~s -> ~p~n", [Tag, Reason]).

spawn_probe(MFA, Tag) ->
    {M, F, A} = MFA,
    {P, Mon} = spawn_monitor(M, F, A),
    Reason = receive {'DOWN', Mon, process, P, R} -> R
             after 5000 -> no_down end,
    io:format("~s -> ~kw~n", [Tag, Reason]).

%% These are real loaded BEAM folds, not native higher-order registrations.
%% Their callbacks yield and collect with a live accumulator, then either
%% return through the next iteration or unwind with their original exception.
fold_probe(Entry, Module, Mode, Tag) ->
    Parent = self(),
    Callback = fun({_Key, Value}, Acc) ->
        erlang:yield(),
        erlang:garbage_collect(),
        Parent ! {callback, self(), {Value, Acc}},
        case Mode of
            normal -> Acc + 1;
            error -> erlang:error(callback_boom)
        end
    end,
    Rows = [{1,a}, {2,b}, {3,c}],
    T = ets:new(entry_fold, [ordered_set, public]),
    try
        true = ets:insert(T, Rows),
        Source = case Module of lists -> Rows; ets -> T end,
        MFA = {Module, foldl, [Callback, 0, Source]},
        {P, Mon} = case Entry of
            spawn -> spawn_monitor(Module, foldl, [Callback, 0, Source]);
            hibernate ->
                Child = spawn(fun() -> dream_hibernate_bif_probe:park(Parent, MFA) end),
                receive {parked, Child} -> ok after 5000 -> error(no_park) end,
                Ref = monitor(process, Child),
                Child ! wake,
                {Child, Ref}
        end,
        Reason = receive {'DOWN', Mon, process, P, R} -> R
                 after 5000 -> no_down end,
        Observed = collect_callbacks(P, []),
        Expected = case Mode of normal -> [{a,0},{b,1},{c,2}]; error -> [{a,0}] end,
        io:format("~s -> ~w~n", [Tag, {Reason, Observed}]),
        Expected = Observed
    after
        ets:delete(T)
    end.

collect_callbacks(P, Acc) ->
    receive {callback, P, Value} -> collect_callbacks(P, [Value | Acc])
    after 0 -> lists:reverse(Acc)
    end.

main() ->
    %% Load erlang.beam first: its `nif_error` stubs are what a module-table
    %% resolution wrongly preferred over the BIF.
    {module, erlang} = code:ensure_loaded(erlang),
    {module, lists} = code:ensure_loaded(lists),
    {module, ets} = code:ensure_loaded(ets),
    probe({erlang, error, [dont_wake_me]}, "error_bif"),
    probe({erlang, self, []}, "self_bif"),
    spawn_probe({erlang, error, [boom]}, "spawn_error_bif"),
    spawn_probe({erlang, self, []}, "spawn_self_bif"),
    probe({erlang, hd, [[]]}, "hd_bif"),
    spawn_probe({erlang, hd, [[]]}, "spawn_hd_bif"),
    probe({lists, reverse, [[a,b,c]]}, "lists_reverse"),
    signal_probe({erlang, error, [dont_wake_me]}, kill, "kill_hibernated"),
    signal_probe({erlang, error, [dont_wake_me]}, shutdown, "shutdown_hibernated"),
    fold_probe(spawn, lists, normal, "spawn_lists_fold"),
    fold_probe(hibernate, lists, normal, "hibernate_lists_fold"),
    fold_probe(spawn, lists, error, "spawn_lists_error"),
    fold_probe(hibernate, lists, error, "hibernate_lists_error"),
    halt(0).

ets_entries() ->
    {module, erlang} = code:ensure_loaded(erlang),
    {module, lists} = code:ensure_loaded(lists),
    {module, ets} = code:ensure_loaded(ets),
    fold_probe(spawn, ets, normal, "spawn_ets_fold"),
    fold_probe(hibernate, ets, normal, "hibernate_ets_fold"),
    fold_probe(spawn, ets, error, "spawn_ets_error"),
    fold_probe(hibernate, ets, error, "hibernate_ets_error"),
    halt(0).

ets_endpoint_entries() ->
    {module, ets} = code:ensure_loaded(ets),
    Table = ets:new(entry_endpoints, [ordered_set, public]),
    Private = ets:new(entry_endpoint_private, [ordered_set, named_table, private]),
    try
        true = ets:insert(Table, [{1.0, first}, {3.0, last}]),
        spawn_probe({ets, first_lookup, [Table]}, "spawn_first_lookup"),
        spawn_probe({ets, last_lookup, [Table]}, "spawn_last_lookup"),
        probe({ets, first_lookup, [Table]}, "hibernate_first_lookup"),
        probe({ets, last_lookup, [Table]}, "hibernate_last_lookup"),
        spawn_probe({ets, first_lookup, [ets_endpoint_not_found]}, "spawn_first_lookup_badarg"),
        probe({ets, last_lookup, [ets_endpoint_not_found]}, "hibernate_last_lookup_badarg"),
        spawn_probe({ets, first_lookup, [[]]}, "spawn_first_lookup_type"),
        probe({ets, last_lookup, [entry_endpoint_private]}, "hibernate_last_lookup_access")
    after
        ets:delete(Table),
        ets:delete(Private)
    end,
    halt(0).

"#;

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn verdicts(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .map(str::to_owned)
        .collect()
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path, entry: &str) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .arg("-eval")
        .arg(format!("dream_hibernate_bif_probe:{entry}()."))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run_probe(entry: &str) -> Option<(String, String)> {
    let otp_root = otp_root()?;
    let dir = tempdir("hibernate-into-bif");
    let path = dir.join("dream_hibernate_bif_probe.erl");
    std::fs::write(&path, PROBE_SRC).expect("write probe source");
    let status = Command::new(otp_root.join("bin").join("erlc"))
        .arg("-o")
        .arg(&*dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile the probe");

    let oracle = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        entry,
    ));
    let observed = run(erl_command(
        support::dream_bin(),
        true,
        &otp_root,
        &dir,
        entry,
    ));
    Some((oracle, observed))
}

/// Native root entries preserve exact errors, failing-BIF frames and normal
/// exit. Loaded lists callbacks retain their own yield, collection and unwind.
#[test]
fn dream_hibernates_into_a_bif_like_otp() {
    let Some((oracle, observed)) = run_probe("main") else {
        return;
    };
    let expected = verdicts(&oracle);
    assert_eq!(
        expected[..6],
        vec![
            "error_bif_status -> waiting",
            "error_bif_exit -> {dont_wake_me,[]}",
            "self_bif_status -> waiting",
            "self_bif_exit -> normal",
            "spawn_error_bif -> {boom,[]}",
            "spawn_self_bif -> normal",
        ],
        "the pinned OTP oracle changed shape:\n{oracle}"
    );
    assert_eq!(
        verdicts(&observed),
        expected,
        "DREAM diverged from the pinned OTP oracle.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}

/// The original loaded ETS fold must reach and return through every callback,
/// rather than fail in an unimplemented combined navigation primitive.
#[test]
fn ets_folds_from_process_entries_match_otp() {
    let Some((oracle, observed)) = run_probe("ets_entries") else {
        return;
    };
    let expected = verdicts(&oracle);
    assert_eq!(
        expected.len(),
        4,
        "complete pinned OTP callback controls: {oracle}"
    );
    assert_eq!(
        expected[..2],
        [
            "spawn_ets_fold -> {normal,[{a,0},{b,1},{c,2}]}",
            "hibernate_ets_fold -> {normal,[{a,0},{b,1},{c,2}]}",
        ],
        "pinned OTP callback returns: {oracle}",
    );
    assert_eq!(
        verdicts(&observed),
        expected,
        "DREAM ETS callback terminals differ.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}

/// Direct native primitive entry uses the same selected table and preserves a
/// genuine failing-BIF frame instead of entering the loaded nif_error stub.
#[test]
fn ets_endpoint_process_entries_match_otp() {
    let Some((oracle, observed)) = run_probe("ets_endpoint_entries") else {
        return;
    };
    let expected = verdicts(&oracle);
    assert_eq!(
        expected.len(),
        12,
        "complete pinned primitive entry controls: {oracle}"
    );
    assert_eq!(
        expected[..2],
        [
            "spawn_first_lookup -> normal",
            "spawn_last_lookup -> normal"
        ],
        "pinned primitive normal exit: {oracle}"
    );
    assert_eq!(
        verdicts(&observed),
        expected,
        "DREAM endpoint process entry differs.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}
