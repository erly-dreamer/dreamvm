//! Differential sweep for two close-and-enumerate surfaces vs OTP 29.0.1.
//!
//! Both probes boot DREAM's full OTP runtime via `dreamvm escript` and the pinned
//! OTP `escript`, then assert line-exact equality on every `tag=value` probe.
//!
//! ## `port_close/1` link-exit (bug: trapping owner never woke)
//!
//! `erlang:port_close/1` terminates the port with reason `normal` and
//! propagates the exit over the open-time owner<->port link
//! (`erts_internal_port_close_1` -> `erts_port_exit(BIF_P, 0, ...)`;
//! `erl_bif_port.c` `erts_link_create`; `io.c` `terminate_port`). A trapping
//! owner receives `{'EXIT', Port, normal}`; a non-trapping owner is unaffected
//! (a `normal` link-exit is silently absorbed). DREAM's `port_close` arm used to
//! discard the owner and send nothing, so a trapping owner blocked until the
//! `receive` timed out.
//!
//! ## `inet:getifaddrs/0` (bug: Ref-shaped socket vs `is_port` guard)
//!
//! DREAM sockets are `Resource` handles, so the default `inet` backend's
//! `prim_inet:getifaddrs(Socket)` (`prim_inet.erl:1108`, guards `is_port`)
//! raises a `function_clause`. DREAM shadows `inet:getifaddrs/0` with a native
//! `getifaddrs(3)` walk. Both DREAM and OTP enumerate the SAME host, so the full
//! `{ok, [{Ifname, Ifopts}]}` term -- interface names, flags, and the host's
//! actual addresses -- is compared exactly.
//!
//! ## Load robustness: the `getifaddrs` host-state window
//!
//! The reference (OTP) and DREAM legs are two SEPARATE subprocess runs, and the
//! OTP leg is captured BEFORE DREAM's leg. DREAM's leg boots the full OTP
//! runtime, which takes ~13s idle and stretches toward the 60s wall cap under a
//! saturated parallel-agent sweep. `getifaddrs` reads LIVE host interface state,
//! and a real host mutates that state on its own schedule: dynamic global IPv6
//! addresses carry finite RA lifetimes (this dev host has one with
//! `preferred_lft` ~260s), Wi-Fi interfaces flap `up`/`running`, and addresses
//! are added/removed by the OS. When such a change lands in the widening gap
//! between the OTP capture and the DREAM capture, the raw `getifaddrs` line
//! differs even though DREAM's shim is byte-correct -- it faithfully reports the
//! host at ITS capture instant, which is simply a later instant than OTP's. This
//! is a host race, not a DREAM divergence and not an internal probe timeout
//! (proven: mutating `lo`'s address set between the two captures diverges ONLY
//! the `getifaddrs` line; every deterministic probe still matches).
//!
//! OTP still brackets the DREAM window with a second, cheap `getifaddrs`-only
//! capture taken right AFTER the DREAM leg. An exact raw match against either
//! endpoint is the fast path. A raw-identical OTP bracket requires raw DREAM
//! equality too. When independently changing interface properties produce a
//! legitimate cross-endpoint snapshot, the fallback compares a
//! duplicate-preserving multiset of canonical interface-component facts: every DREAM count
//! must lie between the two OTP endpoint counts. Stable facts therefore remain
//! exact, while an IPv6 address and an unrelated Wi-Fi hardware address can
//! change independently without requiring DREAM to equal either whole snapshot.
//! Address, netmask, and optional broadcast/destination options are one fact so
//! their documented association cannot be lost during canonicalization.
//!
//! Every snapshot also passes the same shape contract (result/interface/option
//! types plus the documented address adjacency rules). Every non-`getifaddrs`
//! probe remains line-exact and reports a truncated DREAM transcript distinctly
//! (`assert_result_lines_match`). The raw terms stay in failure diagnostics.
//! Two endpoint samples cannot prove that a fact did not appear and disappear
//! entirely between them; exact volatile-history testing would require a
//! controlled shared network namespace, which this ordinary test deliberately
//! does not require.
//!
//! ## Cost
//!
//! Each run boots DREAM's full OTP runtime and the pinned OTP oracle -- slow
//! (~66s under load), but `#[ignore]` was lifted (family 1F) so it runs in the
//! default `nextest` sweep; nextest's per-test process bounds it.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{collections::BTreeMap, fmt::Write as _};
use support::{TempFile, assert_result_lines_match, tempfile};

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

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

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    use std::process::Stdio;
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

fn write_escript(tag: &str, body: &str) -> TempFile {
    tempfile(&format!("port-getifaddrs-{tag}"), ".escript", body)
}

/// Keep only the `tag=value` result lines (lines containing `=`), in order.
fn probe_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|line| line.contains('='))
        .map(str::to_string)
        .collect()
}

/// One snapshot's raw host term, validated atomic facts, and all unrelated
/// deterministic probes.
struct SplitProbeLines {
    raw: Option<String>,
    contract: Option<String>,
    facts: Vec<String>,
    rest: Vec<String>,
}

fn split_getifaddrs(lines: &[String]) -> SplitProbeLines {
    let mut raw = None;
    let mut contract = None;
    let mut facts = Vec::new();
    let mut rest = Vec::new();
    for line in lines {
        if line.starts_with("getifaddrs=") {
            raw = Some(line.clone());
        } else if line.starts_with("getifaddrs_contract=") {
            contract = Some(line.clone());
        } else if line.starts_with("getifaddrs_fact=") {
            facts.push(line.clone());
        } else {
            rest.push(line.clone());
        }
    }
    SplitProbeLines {
        raw,
        contract,
        facts,
        rest,
    }
}

fn fact_counts(facts: &[String]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for fact in facts {
        *counts.entry(fact.as_str()).or_default() += 1;
    }
    counts
}

/// Require every DREAM fact multiplicity to fall inside the componentwise OTP
/// before/after envelope. This preserves duplicates and accepts independent
/// changes without treating the whole interface table as one atomic value.
fn fact_count_envelope_violations(before: &[String], dream: &[String], after: &[String]) -> String {
    let before = fact_counts(before);
    let dream = fact_counts(dream);
    let after = fact_counts(after);
    let mut all = BTreeMap::new();
    for fact in before.keys().chain(dream.keys()).chain(after.keys()) {
        all.insert(*fact, ());
    }

    let mut violations = String::new();
    for fact in all.keys() {
        let before_count = before.get(fact).copied().unwrap_or(0);
        let dream_count = dream.get(fact).copied().unwrap_or(0);
        let after_count = after.get(fact).copied().unwrap_or(0);
        let minimum = before_count.min(after_count);
        let maximum = before_count.max(after_count);
        if !(minimum..=maximum).contains(&dream_count) {
            let _ = writeln!(
                violations,
                "before={before_count} dream={dream_count} after={after_count}: {fact}"
            );
        }
    }
    violations
}

fn snapshot_envelope_violations(
    before_raw: &str,
    before_facts: &[String],
    dream_raw: &str,
    dream_facts: &[String],
    after_raw: &str,
    after_facts: &[String],
) -> String {
    if before_raw == after_raw {
        return if dream_raw == before_raw {
            String::new()
        } else {
            "OTP bracket was stable, but DREAM's raw snapshot differed\n".to_owned()
        };
    }
    if dream_raw == before_raw || dream_raw == after_raw {
        return String::new();
    }
    fact_count_envelope_violations(before_facts, dream_facts, after_facts)
}

fn run_otp(otp_root: &Path, script: &Path) -> Run {
    let mut cmd = Command::new(otp_bin(otp_root, "escript"));
    cmd.arg(script);
    run_bounded(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path) -> Run {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_bounded(cmd, Duration::from_secs(60))
}

// ---------------------------------------------------------------------------
// Probe battery
// ---------------------------------------------------------------------------

/// `port_close/1` link-exit + `inet:getifaddrs/0` structural probe.
const BATTERY_MAIN: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,

    %% --- port_close/1 delivers {'EXIT', Port, normal} to a trapping owner ---
    process_flag(trap_exit, true),
    P1 = open_port({spawn_executable, "/bin/sleep"},
                   [{args, ["30"]}, hide, binary]),
    catch erlang:port_close(P1),
    %% The receive pattern pins From == P1 (a port), so a wrong-typed or
    %% missing From fails the match and times out -- the original bug.
    R1 = receive {'EXIT', P1, Reason} -> Reason after 3000 -> timeout end,
    Pr("pc_trap_reason", R1),
    Pr("pc_trap_from_is_port", is_port(P1)),

    %% --- port_close/1 to a non-trapping owner is silently absorbed ---
    process_flag(trap_exit, false),
    P2 = open_port({spawn_executable, "/bin/sleep"},
                   [{args, ["30"]}, hide, binary]),
    catch erlang:port_close(P2),
    R2 = receive Any -> {unexpected, Any} after 1000 -> no_message end,
    Pr("pc_notrap_msg", R2),
    Pr("pc_notrap_alive", is_process_alive(self())),

    %% --- inet:getifaddrs/0 structural + host-state probe ---
    %% Emit the raw term for exact fast-path comparison and diagnostics, then
    %% one fact per option occurrence for mutation-safe component comparison.
    IfList = emit_getifaddrs(Pr),
    %% A targeted structural assertion that does not depend on host addresses:
    %% the loopback interface is always present with the loopback flag.
    LoOpts = proplists:get_value("lo", IfList),
    LoFlags = proplists:get_value(flags, LoOpts),
    Pr("lo_present", is_list(LoOpts)),
    Pr("lo_is_loopback", lists:member(loopback, LoFlags)),

    halt(0).
"#;

/// Shared snapshot emitter and validator. Facts deliberately retain each option
/// occurrence: the Rust-side envelope compares multiplicities rather than sets.
const GIFA_HELPERS: &str = r#"
emit_getifaddrs(Pr) ->
    Result = inet:getifaddrs(),
    Pr("getifaddrs", Result),
    case valid_getifaddrs(Result) of
        true ->
            Pr("getifaddrs_contract", ok),
            {ok, IfList} = Result,
            lists:foreach(
              fun(Fact) -> Pr("getifaddrs_fact", Fact) end,
              getifaddrs_facts(IfList)),
            IfList;
        false ->
            Pr("getifaddrs_contract", invalid),
            erlang:error({invalid_getifaddrs_shape, Result})
    end.

valid_getifaddrs({ok, IfList}) when is_list(IfList), IfList =/= [] ->
    Names = [Name || {Name, _} <- IfList],
    length(Names) =:= length(IfList) andalso
        length(lists:usort(Names)) =:= length(Names) andalso
        lists:all(fun valid_interface/1, IfList);
valid_getifaddrs(_) ->
    false.

getifaddrs_facts(IfList) ->
    lists:append([interface_facts(Name, Ifopts) || {Name, Ifopts} <- IfList]).

interface_facts(Name, [{flags, Flags} | Rest]) ->
    [{Name, {flags, Flags}} | ifopt_facts(Name, Rest)].

ifopt_facts(_Name, []) ->
    [];
ifopt_facts(Name, [{flags, Flags} | Rest]) ->
    [{Name, {flags, Flags}} | ifopt_facts(Name, Rest)];
ifopt_facts(Name, [{addr, Addr}, {netmask, Netmask},
                   {broadaddr, Broadaddr} | Rest]) ->
    [{Name, {address, {addr, Addr}, {netmask, Netmask},
                      {broadaddr, Broadaddr}}} | ifopt_facts(Name, Rest)];
ifopt_facts(Name, [{addr, Addr}, {netmask, Netmask},
                   {dstaddr, Dstaddr} | Rest]) ->
    [{Name, {address, {addr, Addr}, {netmask, Netmask},
                      {dstaddr, Dstaddr}}} | ifopt_facts(Name, Rest)];
ifopt_facts(Name, [{addr, Addr}, {netmask, Netmask} | Rest]) ->
    [{Name, {address, {addr, Addr}, {netmask, Netmask}}} |
     ifopt_facts(Name, Rest)];
ifopt_facts(Name, [{hwaddr, Hwaddr} | Rest]) ->
    [{Name, {hwaddr, Hwaddr}} | ifopt_facts(Name, Rest)].

valid_interface({Name, [{flags, Flags} | Rest]}) when is_list(Name), Name =/= [] ->
    lists:all(fun(C) -> is_integer(C) andalso C >= 0 end, Name) andalso
        valid_flags(Flags) andalso valid_ifopts(Rest, Flags);
valid_interface(_) ->
    false.

valid_flags(Flags) when is_list(Flags) ->
    Allowed = [up, broadcast, loopback, pointtopoint, running, multicast],
    length(lists:usort(Flags)) =:= length(Flags) andalso
        lists:all(fun(Flag) -> lists:member(Flag, Allowed) end, Flags);
valid_flags(_) ->
    false.

valid_ifopts([], _Flags) ->
    true;
valid_ifopts([{flags, Flags} | Rest], _OldFlags) ->
    valid_flags(Flags) andalso valid_ifopts(Rest, Flags);
valid_ifopts([{addr, Addr}, {netmask, Netmask} | Rest], Flags) ->
    valid_ip(Addr) andalso valid_ip(Netmask) andalso
        tuple_size(Addr) =:= tuple_size(Netmask) andalso
        valid_after_addr(Rest, Flags, tuple_size(Addr));
valid_ifopts([{hwaddr, Hwaddr} | Rest], Flags) ->
    valid_bytes(Hwaddr) andalso valid_ifopts(Rest, Flags);
valid_ifopts(_, _) ->
    false.

valid_after_addr([{broadaddr, Addr} | Rest], Flags, Width) ->
    lists:member(broadcast, Flags) andalso valid_ip(Addr) andalso
        tuple_size(Addr) =:= Width andalso valid_ifopts(Rest, Flags);
valid_after_addr([{dstaddr, Addr} | Rest], Flags, Width) ->
    lists:member(pointtopoint, Flags) andalso valid_ip(Addr) andalso
        tuple_size(Addr) =:= Width andalso valid_ifopts(Rest, Flags);
valid_after_addr(Rest, Flags, _Width) ->
    valid_ifopts(Rest, Flags).

valid_ip(Addr) when is_tuple(Addr), tuple_size(Addr) =:= 4 ->
    lists:all(fun(N) -> is_integer(N) andalso N >= 0 andalso N =< 255 end,
              tuple_to_list(Addr));
valid_ip(Addr) when is_tuple(Addr), tuple_size(Addr) =:= 8 ->
    lists:all(fun(N) -> is_integer(N) andalso N >= 0 andalso N =< 65535 end,
              tuple_to_list(Addr));
valid_ip(_) ->
    false.

valid_bytes(Bytes) when is_list(Bytes) ->
    lists:all(fun(N) -> is_integer(N) andalso N >= 0 andalso N =< 255 end, Bytes);
valid_bytes(_) ->
    false.
"#;

/// `getifaddrs`-only probe, emitted in the same raw/fact/contract shape as the
/// battery. Run on OTP right after DREAM to close the componentwise bracket.
const GIFA_PROBE_MAIN: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    _ = emit_getifaddrs(Pr),
    halt(0).
"#;

fn battery_script() -> String {
    [BATTERY_MAIN, GIFA_HELPERS].concat()
}

fn gifa_probe_script() -> String {
    [GIFA_PROBE_MAIN, GIFA_HELPERS].concat()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn componentwise_fact_envelope_accepts_cross_snapshot_and_preserves_counts() {
    let before = [
        "getifaddrs_fact=stable",
        "getifaddrs_fact=ipv6_old",
        "getifaddrs_fact=hw_old",
        "getifaddrs_fact=duplicate",
        "getifaddrs_fact=duplicate",
    ]
    .map(str::to_owned);
    let after = [
        "getifaddrs_fact=stable",
        "getifaddrs_fact=ipv6_new",
        "getifaddrs_fact=hw_new",
        "getifaddrs_fact=duplicate",
    ]
    .map(str::to_owned);
    let cross_snapshot = [
        "getifaddrs_fact=stable",
        "getifaddrs_fact=ipv6_old",
        "getifaddrs_fact=hw_new",
        "getifaddrs_fact=duplicate",
    ]
    .map(str::to_owned);

    assert!(
        fact_count_envelope_violations(&before, &cross_snapshot, &after).is_empty(),
        "independent old/new component choices must fit the endpoint envelope"
    );

    let mut too_many_duplicates = cross_snapshot.to_vec();
    too_many_duplicates.push("getifaddrs_fact=duplicate".to_owned());
    too_many_duplicates.push("getifaddrs_fact=duplicate".to_owned());
    let violations = fact_count_envelope_violations(&before, &too_many_duplicates, &after);
    assert!(
        violations.contains("before=2 dream=3 after=1: getifaddrs_fact=duplicate"),
        "multiplicity outside the endpoint range must fail: {violations}"
    );
}

#[test]
fn componentwise_fact_envelope_rejects_missing_stable_and_dream_only_facts() {
    let before = ["getifaddrs_fact=stable".to_owned()];
    let after = before.clone();
    let dream = ["getifaddrs_fact=wrong".to_owned()];

    let violations = fact_count_envelope_violations(&before, &dream, &after);
    assert!(
        violations.contains("before=1 dream=0 after=1: getifaddrs_fact=stable"),
        "a missing stable fact must fail: {violations}"
    );
    assert!(
        violations.contains("before=0 dream=1 after=0: getifaddrs_fact=wrong"),
        "a DREAM-only fact must fail: {violations}"
    );
}

#[test]
fn stable_raw_bracket_rejects_reordered_dream_snapshot() {
    let facts = [
        "getifaddrs_fact=one".to_owned(),
        "getifaddrs_fact=two".to_owned(),
    ];
    let reordered = [
        "getifaddrs_fact=two".to_owned(),
        "getifaddrs_fact=one".to_owned(),
    ];

    let violations = snapshot_envelope_violations(
        "getifaddrs=[one,two]",
        &facts,
        "getifaddrs=[two,one]",
        &reordered,
        "getifaddrs=[one,two]",
        &facts,
    );
    assert!(
        violations.contains("OTP bracket was stable"),
        "a stable bracket must retain raw exactness: {violations}"
    );
}

#[test]
fn grouped_address_facts_reject_swapped_netmasks() {
    let before = [
        "getifaddrs_fact={\"eth0\",{address,{addr,a},{netmask,mask_a}}}",
        "getifaddrs_fact={\"eth0\",{address,{addr,b},{netmask,mask_b}}}",
        "getifaddrs_fact={\"eth0\",{hwaddr,old}}",
    ]
    .map(str::to_owned);
    let after = [
        "getifaddrs_fact={\"eth0\",{address,{addr,a},{netmask,mask_a}}}",
        "getifaddrs_fact={\"eth0\",{address,{addr,b},{netmask,mask_b}}}",
        "getifaddrs_fact={\"eth0\",{hwaddr,new}}",
    ]
    .map(str::to_owned);
    let swapped = [
        "getifaddrs_fact={\"eth0\",{address,{addr,a},{netmask,mask_b}}}",
        "getifaddrs_fact={\"eth0\",{address,{addr,b},{netmask,mask_a}}}",
        "getifaddrs_fact={\"eth0\",{hwaddr,old}}",
    ]
    .map(str::to_owned);

    let violations = snapshot_envelope_violations(
        "getifaddrs=before",
        &before,
        "getifaddrs=swapped",
        &swapped,
        "getifaddrs=after",
        &after,
    );
    assert!(
        violations.contains("{addr,a},{netmask,mask_b}"),
        "a swapped address/netmask association must fail: {violations}"
    );
    assert!(
        violations.contains("{addr,b},{netmask,mask_a}"),
        "every swapped address group must remain visible: {violations}"
    );
}

/// Differential `port_close` link-exit + `getifaddrs` sweep: DREAM vs OTP.
#[test]
fn port_exit_and_getifaddrs_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: port_exit_and_getifaddrs_match_otp requires mise OTP 29.0.1 at \
             ~/.local/share/mise/installs/erlang/29.0.1"
        );
        return;
    };

    let battery = battery_script();
    let script = write_escript("battery", &battery);

    // OTP reference.
    let otp_run = run_otp(&otp_root, &script);
    assert!(
        !otp_run.timed_out,
        "OTP escript timed out; stderr:\n{}",
        otp_run.stderr
    );
    assert_eq!(
        otp_run.code, 0,
        "OTP escript failed; stderr:\n{}\nstdout:\n{}",
        otp_run.stderr, otp_run.stdout
    );
    let otp_lines = probe_lines(&otp_run.stdout);
    assert!(
        !otp_lines.is_empty(),
        "OTP produced no probe lines; raw stdout:\n{}",
        otp_run.stdout
    );

    // DREAM.
    let dream_run = run_dream(&otp_root, &script);
    assert!(
        !dream_run.timed_out,
        "dreamvm escript timed out; stderr:\n{}",
        dream_run.stderr
    );
    assert_eq!(
        dream_run.code, 0,
        "dreamvm escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr, dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    // Bracket the DREAM window with a second OTP capture. Whole-term equality
    // against either endpoint is the fast path; otherwise the fact-count
    // envelope below permits independent component transitions while keeping
    // every stable component exact.
    let gifa_probe = gifa_probe_script();
    let gifa_script = write_escript("gifa-after", &gifa_probe);
    let gifa_after_run = run_otp(&otp_root, &gifa_script);
    assert!(
        !gifa_after_run.timed_out,
        "OTP getifaddrs bracket probe timed out; stderr:\n{}",
        gifa_after_run.stderr
    );
    assert_eq!(
        gifa_after_run.code, 0,
        "OTP getifaddrs bracket probe failed; stderr:\n{}\nstdout:\n{}",
        gifa_after_run.stderr, gifa_after_run.stdout
    );

    let otp_before = split_getifaddrs(&otp_lines);
    let dream = split_getifaddrs(&dream_lines);
    let otp_after = split_getifaddrs(&probe_lines(&gifa_after_run.stdout));

    // Every deterministic probe must match line-exact; a shorter DREAM side is
    // reported as a truncation (self-truncation signature under load) rather than
    // an unreadable bare list diff.
    assert_result_lines_match(
        &dream.rest,
        &otp_before.rest,
        &dream_run.stderr,
        "port_close / lo structural probes",
    );

    for (label, contract) in [
        ("OTP before", otp_before.contract.as_deref()),
        ("DREAM", dream.contract.as_deref()),
        ("OTP after", otp_after.contract.as_deref()),
    ] {
        assert_eq!(
            contract,
            Some("getifaddrs_contract=ok"),
            "{label} getifaddrs snapshot failed or omitted its shape contract"
        );
    }

    let otp_gifa_before = otp_before
        .raw
        .as_deref()
        .expect("OTP battery emitted no getifaddrs line");
    let dream_gifa = dream
        .raw
        .as_deref()
        .expect("DREAM battery emitted no getifaddrs line");
    let otp_gifa_after = otp_after
        .raw
        .as_deref()
        .expect("OTP bracket probe emitted no getifaddrs line");

    // A stable raw bracket remains fully exact. Only a changed bracket admits
    // the componentwise fallback for an independently-changing cross snapshot.
    let violations = snapshot_envelope_violations(
        otp_gifa_before,
        &otp_before.facts,
        dream_gifa,
        &dream.facts,
        otp_gifa_after,
        &otp_after.facts,
    );
    assert!(
        violations.is_empty(),
        "DREAM getifaddrs snapshot escaped the OTP before/after contract:\n\
         {violations}\
         --- OTP before raw ---\n{otp_gifa_before}\n\
         --- OTP after raw ---\n{otp_gifa_after}\n\
         --- DREAM raw ---\n{dream_gifa}"
    );
}
