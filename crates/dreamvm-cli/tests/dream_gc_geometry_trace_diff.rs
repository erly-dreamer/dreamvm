//! Differential test: the heap geometry of a process that only allocates
//! garbage, or garbage plus a slowly growing live tail, follows OTP-29's
//! `erl_gc.c` collection by collection.
//!
//! # What it proves
//!
//! For each collection the trace reports the kind and the young and old block
//! sizes after it. Those are the sizing rules observed directly:
//!
//! - a minor with no old heap and no mature data is a full sweep
//!   (`erl_gc.c:1432` onward), and a minor that sees mature data allocates the
//!   old heap at `next_heap_size(size_before, 1)` even when every mature word
//!   has died, so `old_heap_block_size` is nonzero after the second
//!   collection of a churning process;
//! - the young block stays on the table size the replacement rule selects
//!   (`erl_gc.c:1459-1523`).
//!
//! `cons` allocates only garbage; `mixed` keeps every tenth cell. The first
//! thirty collections of each must agree word for word. Live-heavy shapes are
//! not compared here: DREAM's term representation puts a few words more live
//! data in a young heap than OTP's for the same program, which moves a
//! `next_heap_size` class boundary by itself.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

mod support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

const PROBE: &str = r#"
main(_) ->
    [run(S) || S <- [cons, mixed]],
    halt(0).

run(Script) ->
    Self = self(),
    P = spawn(fun() -> receive go -> ok end, body(Script), Self ! done end),
    erlang:trace(P, true, [garbage_collection]),
    P ! go,
    receive done -> ok after 30000 -> halt(3) end,
    D = erlang:trace_delivered(P),
    receive {trace_delivered, P, D} -> ok after 10000 -> halt(4) end,
    Seq = lists:sublist(drain([]), 30),
    io:format("~p=~p~n", [Script, Seq]).

body(cons) -> cons(3000);
body(mixed) -> mixed(1500, []).

cons(0) -> ok;
cons(N) -> _ = mk(20, []), cons(N - 1).
mixed(0, A) -> A;
mixed(N, A) -> _ = mk(30, []), mixed(N - 1, case N rem 10 of 0 -> [N | A]; _ -> A end).
mk(0, A) -> A;
mk(N, A) -> mk(N - 1, [N | A]).

drain(Acc) ->
    receive
        {trace, _, T, I} when T =:= gc_minor_end; T =:= gc_major_end ->
            G = fun(K) -> proplists:get_value(K, I) end,
            drain([{T, G(heap_block_size), G(old_heap_block_size)} | Acc]);
        {trace, _, _, _} -> drain(Acc)
    after 0 -> lists:reverse(Acc) end.
"#;

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

#[test]
fn churning_processes_follow_otps_collection_geometry() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script: TempFile = executable_tempfile(
        "gc-geometry-trace",
        ".escript",
        format!("#!/usr/bin/env escript\n%%! -noshell\n{PROBE}"),
    );

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));
    assert!(
        otp.contains("cons=[") && otp.contains("mixed=["),
        "OTP sanity: expected both sequences; got:\n{otp}"
    );

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's collection geometry diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
