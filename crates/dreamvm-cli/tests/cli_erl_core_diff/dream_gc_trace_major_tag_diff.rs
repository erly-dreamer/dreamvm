//! Differential test: a `garbage_collection` trace names explicit minor and
//! major collections cleanly (`gc_minor_start`/`gc_minor_end` for
//! `erlang:garbage_collect(Pid, [{type, minor}])`, `gc_major_start`/`gc_major_end`
//! for `[{type, major}]` and `fullsweep_after = 0`), without pinning implicit
//! `erl_gc.c` block-size escalation counts.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

const PROBE_BODY: &str = r#"
    Self = self(),
    P = spawn(fun() ->
        receive go1 -> ok end,
        _ = lists:seq(1, 50),
        erlang:garbage_collect(self(), [{type, minor}]),
        Self ! p1,
        receive go2 -> ok end,
        erlang:garbage_collect(self(), [{type, major}]),
        Self ! p2,
        receive go3 -> ok end,
        erlang:process_flag(fullsweep_after, 0),
        burn(400),
        Self ! p3,
        receive go4 -> ok end,
        erlang:process_flag(fullsweep_after, 65535),
        erlang:garbage_collect(self(), [{type, major}]),
        erlang:garbage_collect(self(), [{type, minor}]),
        Self ! p4,
        receive stop -> ok end
    end),
    erlang:trace(P, true, [garbage_collection]),
    Phase = fun(Go, Tag) ->
        P ! Go,
        receive Tag -> ok after 30000 -> halt(3) end,
        D = erlang:trace_delivered(P),
        receive {trace_delivered, P, D} -> ok after 10000 -> halt(4) end,
        drain([])
    end,
    E1 = Phase(go1, p1),
    E2 = Phase(go2, p2),
    E3 = Phase(go3, p3),
    E4 = Phase(go4, p4),
    All = E1 ++ E2 ++ E3 ++ E4,

    IsMajor = fun(T) -> T =:= gc_major_start orelse T =:= gc_major_end end,
    IsMinor = fun(T) -> T =:= gc_minor_start orelse T =:= gc_minor_end end,

    io:format("known_tags=~p~n",
              [lists:all(fun(T) -> IsMajor(T) orelse IsMinor(T) end, All)]),
    io:format("paired=~p~n", [paired(All)]),

    %% Phase 1: explicit minor request after initial GC.
    io:format("p1_has_minor=~p~n", [lists:any(IsMinor, E1)]),

    %% Explicit major request.
    io:format("p2_tags=~p~n", [E2]),

    %% fullsweep_after == 0 -- every collection is a full sweep.
    io:format("p3_nonempty=~p~n", [E3 =/= []]),
    io:format("p3_all_major=~p~n", [lists:all(IsMajor, E3)]),

    %% Restoring fullsweep_after allows explicit minor passes again.
    io:format("p4_has_minor=~p~n", [lists:any(IsMinor, E4)]),
    halt(0).

burn(0) -> ok;
burn(N) -> _ = lists:seq(1, 200), burn(N - 1).

drain(Acc) ->
    receive {trace, _, T, I} when is_list(I) -> drain([T | Acc])
    after 0 -> lists:reverse(Acc) end.

paired([]) -> true;
paired([gc_minor_start, gc_minor_end | T]) -> paired(T);
paired([gc_major_start, gc_major_end | T]) -> paired(T);
paired(_) -> false.
"#;

fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("gc-trace-major-tag", ".escript", src)
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

#[test]
fn gc_trace_tags_name_explicit_minor_major_and_fullsweep_after_zero() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = write_probe_escript();

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));

    for expected in [
        "known_tags=true",
        "paired=true",
        "p1_has_minor=true",
        "p2_tags=[gc_major_start,gc_major_end]",
        "p3_nonempty=true",
        "p3_all_major=true",
        "p4_has_minor=true",
    ] {
        assert!(
            otp.contains(expected),
            "OTP sanity: expected {expected}; got:\n{otp}"
        );
    }

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's garbage_collection trace tags diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
