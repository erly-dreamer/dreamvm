//! Differential test for `pg:demonitor/2`'s self-mailbox flush, driving the real
//! bytecode dispatch path in `dreamvm escript` and byte-comparing against OTP
//! 29.0.5.
//!
//! OTP `pg:demonitor(Scope, Ref)` unsubscribes the caller, then runs `flush/1`
//! (`lib/kernel/src/pg.erl:672`):
//!
//! ```erlang
//! flush(Ref) ->
//!     receive
//!         {Ref, Verb, _Group, _Pids} when Verb =:= join; Verb =:= leave ->
//!             flush(Ref)
//!     after 0 ->
//!         ok
//!     end.
//! ```
//!
//! So any `{Ref, join|leave, _, _}` membership notification already queued in the
//! caller's mailbox is removed by `demonitor`, while unrelated messages stay put.
//!
//! ## Why this lives at the `dreamvm escript` (bytecode) level
//!
//! The default runtime executes OTP's real `pg.beam`, including its bytecode
//! `flush/1` loop. The selected runtime keeps those wrappers but overrides the
//! host-dispatch arity and performs the same reference-specific mailbox sweep
//! in its destination-owned resume terminal. This test is shared by both build
//! shapes, so either implementation goes red if it leaks a queued membership
//! notification or removes an unrelated message.
//!
//! The flush is driven deterministically: the caller queues a synthetic
//! `{Ref, join, ...}` and `{Ref, leave, ...}` (the predicate matches by `Ref`
//! identity + the `join`/`leave` verb, not by a live membership change) plus an
//! unrelated message that must stay put. No cross-node timing is involved, so the
//! comparison is exact on any box.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile};

use std::path::Path;
use std::process::Command;

/// Probe exercising `pg:demonitor/2` self-mailbox flush, direct
/// `data_publisher` `'$gen_call'` parity (`{subscribe, scope}`,
/// `{subscribe, {group, Group}}`, `{unsubscribe, Ref}`), and subscriber
/// process exit cleanup.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = pg:start_link(test_scope),

    %% 1. Synthetic notifications + demonitor flush
    {Ref, _Members} = pg:monitor_scope(test_scope),
    io:format("ref_is_reference=~p~n", [is_reference(Ref)]),

    self() ! {Ref, join, group_a, [self()]},
    self() ! {Ref, leave, group_b, [self()]},
    self() ! {unrelated, keep_me},

    DemonRet = pg:demonitor(test_scope, Ref),
    io:format("demonitor_ret=~p~n", [DemonRet]),

    AfterJoin = receive {Ref, join, _, _} -> still_here after 0 -> flushed end,
    io:format("join_after_demonitor=~p~n", [AfterJoin]),
    AfterLeave = receive {Ref, leave, _, _} -> still_here after 0 -> flushed end,
    io:format("leave_after_demonitor=~p~n", [AfterLeave]),
    Kept = receive {unrelated, K} -> {kept, K} after 0 -> not_kept end,
    io:format("unrelated=~p~n", [Kept]),

    %% 2. Real pg:monitor_scope + join + demonitor flush
    {RealRef, _} = pg:monitor_scope(test_scope),
    ok = pg:join(test_scope, real_group, self()),
    DemonRet1 = pg:demonitor(test_scope, RealRef),
    RealFlushed = receive {RealRef, join, _, _} -> still_here after 0 -> flushed end,
    io:format("real_demonitor_ret=~p~n", [DemonRet1]),
    io:format("real_join_after_demonitor=~p~n", [RealFlushed]),

    %% 3. Direct gen_server:call {subscribe, scope}
    {ScopeRef, ScopeMap} = gen_server:call(test_scope, {subscribe, scope}),
    io:format("scope_ref_is_ref=~p~n", [is_reference(ScopeRef)]),
    io:format("scope_map_has_group=~p~n", [maps:is_key(real_group, ScopeMap)]),
    io:format("scope_map_members=~p~n", [maps:get(real_group, ScopeMap) =:= [self()]]),

    %% 4. Direct gen_server:call {subscribe, {group, Group}}
    {GroupRef, GroupMembers} = gen_server:call(test_scope, {subscribe, {group, real_group}}),
    io:format("group_ref_is_ref=~p~n", [is_reference(GroupRef)]),
    io:format("group_members=~p~n", [GroupMembers =:= [self()]]),

    %% 5. Direct gen_server:call {unsubscribe, Ref}
    UnsubScope = gen_server:call(test_scope, {unsubscribe, ScopeRef}),
    UnsubGroup = gen_server:call(test_scope, {unsubscribe, GroupRef}),
    UnsubUnknown = gen_server:call(test_scope, {unsubscribe, make_ref()}),
    io:format("unsub_scope=~p~n", [UnsubScope]),
    io:format("unsub_group=~p~n", [UnsubGroup]),
    io:format("unsub_unknown=~p~n", [UnsubUnknown]),

    %% 6. Subscriber exit DOWN cleanup
    Parent = self(),
    Child = spawn(fun() ->
        {CRef, _} = gen_server:call(test_scope, {subscribe, {group, real_group}}),
        Parent ! {subscribed, CRef},
        receive exit_now -> ok end
    end),
    MRef = monitor(process, Child),
    CRef = receive {subscribed, R} -> R end,
    Child ! exit_now,
    receive {'DOWN', MRef, process, Child, _} -> ok end,
    UnsubDead = gen_server:call(test_scope, {unsubscribe, CRef}),
    io:format("unsub_dead_child_ref=~p~n", [UnsubDead]),
    halt(0).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` under both OTP `escript` and `dreamvm escript`, returning
/// `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// `pg:demonitor/2` must match the pinned OTP byte-for-byte: a real `Ref` from
/// `monitor_scope`, an `ok` return, both queued `{Ref, join|leave, _, _}`
/// membership notifications flushed from the caller's mailbox, and the unrelated
/// message left in place. Direct managed scope calls `{subscribe, scope}`,
/// `{subscribe, {group, Group}}`, and `{unsubscribe, Ref}` must match OTP exactly.
#[test]
fn pg_demonitor_flush_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: pg_demonitor_flush_matches_otp requires mise-pinned OTP");
        return;
    };
    let script = write_probe("pg-demonitor-flush", PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);

    let labels = [
        "ref_is_reference",
        "demonitor_ret",
        "join_after_demonitor",
        "leave_after_demonitor",
        "unrelated",
        "real_demonitor_ret",
        "real_join_after_demonitor",
        "scope_ref_is_ref",
        "scope_map_has_group",
        "scope_map_members",
        "group_ref_is_ref",
        "group_members",
        "unsub_scope",
        "unsub_group",
        "unsub_unknown",
        "unsub_dead_child_ref",
    ];

    // Sanity: pin the pinned OTP baseline so a future OTP change is loud.
    let expected = [
        ("ref_is_reference", "ref_is_reference=true"),
        ("demonitor_ret", "demonitor_ret=ok"),
        ("join_after_demonitor", "join_after_demonitor=flushed"),
        ("leave_after_demonitor", "leave_after_demonitor=flushed"),
        ("unrelated", "unrelated={kept,keep_me}"),
        ("real_demonitor_ret", "real_demonitor_ret=ok"),
        (
            "real_join_after_demonitor",
            "real_join_after_demonitor=flushed",
        ),
        ("scope_ref_is_ref", "scope_ref_is_ref=true"),
        ("scope_map_has_group", "scope_map_has_group=true"),
        ("scope_map_members", "scope_map_members=true"),
        ("group_ref_is_ref", "group_ref_is_ref=true"),
        ("group_members", "group_members=true"),
        ("unsub_scope", "unsub_scope=ok"),
        ("unsub_group", "unsub_group=ok"),
        ("unsub_unknown", "unsub_unknown=ok"),
        ("unsub_dead_child_ref", "unsub_dead_child_ref=ok"),
    ];
    for (label, want) in expected {
        assert_eq!(
            result_line(&otp_stdout, label),
            Some(want),
            "sanity: pinned OTP pg:demonitor/2 flush baseline changed for {label}:\n{otp_stdout}"
        );
    }

    for label in labels {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "pg:demonitor/2 diverged from the pinned OTP for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (demonitor flushes queued {{Ref, join|leave, _, _}} notifications from \
              the caller's mailbox via pg:flush/1 while unrelated messages stay put)"
        );
    }
}
