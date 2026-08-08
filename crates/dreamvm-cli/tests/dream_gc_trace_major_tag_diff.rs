//! Differential test: a `garbage_collection` trace must name the collection it
//! actually ran -- `gc_major_start` / `gc_major_end` for a full sweep,
//! `gc_minor_start` / `gc_minor_end` for a generational pass -- on DREAM
//! exactly as on OTP-29.
//!
//! # What it proves
//!
//! OTP picks the branch BEFORE it traces:
//!
//! ```c
//! if (GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) & F_NEED_FULLSWEEP)) {
//!     if (ERTS_IS_P_TRACED_FL(p, F_TRACE_GC))
//!         trace_gc(p, am_gc_minor_start, need, THE_NON_VALUE);
//!     ...
//!     gc_trace_end_tag = am_gc_minor_end;
//! } else {
//! do_major_collection:
//!     if (ERTS_IS_P_TRACED_FL(p, F_TRACE_GC))
//!         trace_gc(p, am_gc_major_start, need, THE_NON_VALUE);
//! ```
//!
//! (`erl_gc.c:800`-`:835`.) The end tag is whatever the taken branch recorded,
//! so a start and its end always agree on the kind. DREAM emitted
//! `gc_minor_start` / `gc_minor_end` unconditionally, so a full sweep was
//! reported as a generational pass and any consumer counting major collections
//! from the trace stream saw zero.
//!
//! The two forced-major routes are probed separately because they reach the
//! decision differently:
//!
//! - `erlang:garbage_collect/0` is `erts_internal:garbage_collect(major)`,
//!   which sets `F_NEED_FULLSWEEP` before calling the collector
//!   (`bif.c:4071`). One collection, unambiguously major.
//! - `process_flag(fullsweep_after, 0)` sets `MAX_GEN_GCS` to zero, so
//!   `GEN_GCS(p) < MAX_GEN_GCS(p)` can never hold and EVERY subsequent
//!   allocation-driven collection is a full sweep. This is the route that
//!   forced DREAM's fix to read the escalation predicate up front instead of
//!   discovering the escalation inside `gc_minor_roots`.
//!
//! # Why the probes are comparable
//!
//! Heap sizing differs between a Rust VM and C BEAM, so the NUMBER of
//! collections in an allocation phase is not comparable and neither is the
//! exact event list of a phase driven only by allocation. What is comparable is
//! the KIND each engine reports for a collection whose kind the BEAM semantics
//! fix: the explicit full sweep, and every collection taken while
//! `fullsweep_after` is zero. Those collapse to a tag list or a boolean. No
//! pids, refs, counters, or word counts are printed.
//!
//! `erlang:trace_delivered/1` fences each phase so an event cannot be
//! attributed to the wrong one, and the tracee parks in a `receive` between
//! phases so it allocates nothing while the fence drains.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/escript").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The probe.
///
/// Phase 1 drives collections by allocation alone and only has to contain a
/// minor pair. Phase 2 is one explicit `erlang:garbage_collect/0`. Phase 3 runs
/// under `fullsweep_after == 0`, where every collection must be major. Phase 4
/// restores the default so a VM that simply hardcoded `major` after phase 3 is
/// caught.
const PROBE_BODY: &str = r#"
    Self = self(),
    P = spawn(fun() ->
        receive go1 -> ok end, burn(400), Self ! p1,
        receive go2 -> ok end, erlang:garbage_collect(), Self ! p2,
        receive go3 -> ok end,
            erlang:process_flag(fullsweep_after, 0), burn(400), Self ! p3,
        receive go4 -> ok end,
            erlang:process_flag(fullsweep_after, 65535),
            erlang:garbage_collect(), burn(400), Self ! p4,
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

    %% Every event is one of the four known tags, and each start is immediately
    %% followed by the end of the SAME kind.
    io:format("known_tags=~p~n",
              [lists:all(fun(T) -> IsMajor(T) orelse IsMinor(T) end, All)]),
    io:format("paired=~p~n", [paired(All)]),

    %% Phase 1: allocation-driven. Count and mix are heap-sizing dependent, so
    %% only the presence of a generational pass is comparable.
    io:format("p1_has_minor=~p~n", [lists:any(IsMinor, E1)]),

    %% Phase 2: one explicit full sweep, exactly.
    io:format("p2_tags=~p~n", [E2]),

    %% Phase 3: fullsweep_after == 0 -- every collection is a full sweep.
    io:format("p3_nonempty=~p~n", [E3 =/= []]),
    io:format("p3_all_major=~p~n", [lists:all(IsMajor, E3)]),

    %% Phase 4: the default is back, so generational passes return.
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

/// Keep only the `key=value` probe lines, in order.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let t = line.trim();
        if let Some((key, _)) = t.split_once('=')
            && !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

#[test]
fn gc_trace_tags_name_the_collection_kind_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = write_probe_escript();

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));

    // Oracle sanity: if OTP itself does not exhibit these, the probe is not
    // measuring what the module comment claims.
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

    let dream = run(Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's garbage_collection trace tags diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
