//! Differential sweep of mnesia transaction CONCURRENCY, ISOLATION and explicit
//! LOCKS (single-node, RAM schema) vs OTP 29.0.1.
//!
//! Where `dream_mnesia_advanced_diff` covers the single-process operation surface
//! (transactions, dirty ops, select/index, table management) and
//! `dream_mnesia_deep_diff` covers the disc persistence/control surface, this
//! sweep closes the remaining v0.6 local-table scope item: the *multi-process*
//! behaviour the OTP `mnesia_locker` enforces -- read-your-writes inside a
//! transaction, explicit lock acquisition (`lock/2`, `read_lock_table/1`,
//! `write_lock_table/1`), the transaction-vs-dirty isolation boundary, and the
//! `transaction/2` retry-budget arity.
//!
//! mnesia runs as real OTP stdlib bytecode on DREAM, layered over DREAM's own
//! ETS registry, the term/match-spec machinery, and -- critically for this
//! sweep -- the DREAM scheduler's inter-process message delivery (the locker
//! protocol is pure message passing between the transaction process and the
//! `mnesia_locker` server). A divergence here therefore routes into the DREAM
//! ETS / BIF / scheduler layer, never into `mnesia.beam`.
//!
//! ## Surface covered (byte-identical to OTP 29.0.1)
//!
//! - **Read-your-writes:** a transaction observes its own uncommitted `write`
//!   and a same-transaction `delete` hides the prior write.
//! - **Explicit locks:** `mnesia:lock({table,_}, read|write)`,
//!   `mnesia:lock({record,_,_}, read|write)`, `read_lock_table/1`,
//!   `write_lock_table/1`. Write-lock grants return the holding node list
//!   (mapped to a fixed `thisnode` atom so the probe is node-name portable; both
//!   VMs run non-distributed as `nonode@nohost`).
//! - **Non-contended concurrency:** 10 transactions writing disjoint keys
//!   concurrently all commit and land their data -- the cross-scheduler send
//!   path under independent (lock-free) transactions.
//! - **Transaction-vs-dirty isolation:** a `dirty_read` from a concurrent
//!   process does NOT see a write an in-flight transaction holds uncommitted
//!   (it reads committed ETS state), and DOES see it once the transaction
//!   commits. The ordering is made deterministic by a message handshake: the
//!   reader only reads after the writer confirms it has written and is blocked
//!   pre-commit.
//! - **Retry-budget arity:** `transaction/2` with an integer budget and
//!   `infinity` commits identically to `transaction/1` with no contention.
//!
//! ## Contended multi-writer concurrency (green via the ADR-0022 bridge)
//!
//! The *contended* multi-writer case (N transactions serializing on a single
//! write-locked key) is also covered, by
//! `dream_mnesia_contended_txn_cross_scheduler_matches_otp` below. Under >=2
//! schedulers it previously wedged: some transactions never completed (DREAM did
//! not lose updates -- the completed ones serialized correctly -- but the wedged
//! ones never made progress). The 2026-06-29 root-cause investigation traced this
//! NOT to a cross-scheduler wakeup gap (the bare-`receive` wakeup fires; that path
//! is pinned by `dreamvm-sched`'s `cross_sched_bare_receive_wakeup` test) but to
//! steal-on-idle process MIGRATION breaking per-sender-pair message FIFO: when a
//! transaction process migrates between scheduler tables mid-protocol, its inbound
//! messages split across the old home's forward-on-miss and the new home's direct
//! route and reorder, corrupting mnesia's locker/tm handshake. The v0.6 fix is the
//! ADR-0022 placement-only bridge (`dreamvm-sched`'s `steal_enabled` defaults OFF,
//! so migration is disabled and the runtime distributes load by placement); the
//! proper fix is ADR-0022's decoupled per-process delivery. With the bridge the
//! contended case is deterministically byte-identical to OTP, so its reproducer is
//! un-ignored and runs in the battery.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly rather than silently re-pinning); DREAM
//! is then asserted to emit identical lines. Node names in lock-grant results
//! are normalised inside the probe so no non-portable artifact leaks in.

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

/// The mnesia-concurrency driver escript. Each probe prints exactly one
/// `<tag>|<term>` line. The only normalisation is `nodesub/1`, which maps the
/// local node name in a lock-grant node list to the fixed atom `thisnode` so the
/// probe does not depend on the (identical, but incidental) `nonode@nohost`
/// default.
const STABLE_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    application:set_env(mnesia, schema_location, ram),
    ok = mnesia:start(),
    read_your_writes(),
    explicit_locks(),
    non_contended(),
    dirty_isolation(),
    retries_arg(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

%% node() appears in write-lock grant results; map it to a fixed atom so the
%% probe is portable across node names (both VMs run as nonode@nohost here).
nodesub({atomic, L}) when is_list(L) -> {atomic, [sub(X) || X <- L]};
nodesub(Other) -> Other.
sub(N) when N =:= node() -> thisnode;
sub(X) -> X.

read_your_writes() ->
    {atomic, ok} = mnesia:create_table(ryw, [{attributes,[k,v]},{type,set}]),
    p("ryw", mnesia:transaction(fun() ->
        mnesia:write({ryw,1,first}),  R1 = mnesia:read(ryw,1),
        mnesia:write({ryw,1,second}), R2 = mnesia:read(ryw,1),
        {R1, R2}
    end)),
    p("ryw_delete", mnesia:transaction(fun() ->
        mnesia:write({ryw,2,x}), mnesia:delete({ryw,2}), mnesia:read(ryw,2)
    end)).

explicit_locks() ->
    {atomic, ok} = mnesia:create_table(el, [{attributes,[k,v]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({el,1,a}) end),
    p("lock_tab_read",    nodesub(mnesia:transaction(fun() -> mnesia:lock({table, el}, read) end))),
    p("lock_tab_write",   nodesub(mnesia:transaction(fun() -> mnesia:lock({table, el}, write) end))),
    p("read_lock_table",  mnesia:transaction(fun() -> mnesia:read_lock_table(el) end)),
    p("write_lock_table", mnesia:transaction(fun() -> mnesia:write_lock_table(el) end)),
    p("lock_rec_read",    nodesub(mnesia:transaction(fun() -> mnesia:lock({record, el, 1}, read) end))),
    p("lock_rec_write",   nodesub(mnesia:transaction(fun() -> mnesia:lock({record, el, 1}, write) end))).

%% 10 transactions write disjoint keys concurrently: no lock contention, every
%% transaction commits and lands its row. Exercises the cross-scheduler send of
%% the {d, Result} replies back to the coordinator.
non_contended() ->
    {atomic, ok} = mnesia:create_table(nc, [{attributes,[k,v]},{type,set}]),
    Self = self(), N = 10,
    [spawn(fun() ->
        R = mnesia:transaction(fun() -> mnesia:write({nc, K, K*2}) end),
        Self ! {d, R}
     end) || K <- lists:seq(1, N)],
    [receive {d, {atomic, ok}} -> ok end || _ <- lists:seq(1, N)],
    p("non_contended_size", mnesia:table_info(nc, size)),
    p("non_contended_data", mnesia:transaction(fun() ->
        lists:sort(mnesia:select(nc, [{'_', [], ['$_']}])) end)).

%% Isolation boundary: a dirty_read from a concurrent process must not see a
%% write an in-flight transaction holds uncommitted, and must see it after the
%% transaction commits. The handshake makes the ordering deterministic.
dirty_isolation() ->
    {atomic, ok} = mnesia:create_table(iso, [{attributes,[k,v]},{type,set}]),
    Coord = self(),
    Writer = spawn(fun() ->
        R = mnesia:transaction(fun() ->
            mnesia:write({iso, 1, committed}),
            Coord ! written,
            receive go -> ok end
        end),
        Coord ! {committed, R}
    end),
    receive written -> ok end,
    p("dirty_during_txn", mnesia:dirty_read(iso, 1)),
    Writer ! go,
    receive {committed, {atomic, ok}} -> ok end,
    p("dirty_after_commit", mnesia:dirty_read(iso, 1)).

retries_arg() ->
    {atomic, ok} = mnesia:create_table(rt, [{attributes,[k,v]},{type,set}]),
    p("txn_retries_int", mnesia:transaction(fun() -> mnesia:write({rt,1,x}), mnesia:read(rt,1) end, 3)),
    p("txn_retries_inf", mnesia:transaction(fun() -> mnesia:read(rt,1) end, infinity)).
"#;

/// The contended-transaction driver: `N` transactions each increment one
/// write-locked counter key by 1. A correct VM serializes them, so every
/// transaction commits (`workers_done == N`) and the final value is `N`.
///
/// Self-bounding so it can never hang the test: the coordinator gives the
/// workers a fixed budget, then counts the commits with a non-blocking drain and
/// reads the final value with a LOCK-FREE `dirty_read` (so the coordinator cannot
/// itself wedge on the contended lock). On DREAM under >=2 schedulers some
/// workers wedge in the locker's lock-grant `receive` and never reply, so
/// `workers_done < N` -- the divergence this `#[ignore]`d test pins.
const CONTENDED_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    application:set_env(mnesia, schema_location, ram),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(cnt, [{attributes,[k,v]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({cnt, c, 0}) end),
    Self = self(), N = 40,
    [spawn(fun() ->
        R = mnesia:transaction(fun() ->
            [{cnt, c, V}] = mnesia:read(cnt, c),
            mnesia:write({cnt, c, V+1})
        end),
        Self ! {done, R}
     end) || _ <- lists:seq(1, N)],
    timer:sleep(10000),
    io:format("workers_done|~p~n", [drain(0)]),
    io:format("counter_final|~0p~n", [mnesia:dirty_read(cnt, c)]),
    halt(0).

drain(N) -> receive {done, {atomic, ok}} -> drain(N+1) after 0 -> N end.
"#;

/// Write `body` to a fresh executable `.escript` under the temp dir.
fn write_script(stem: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-{stem}-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|term` result lines, in driver order. A result line is
/// exactly `<tag>|<term>` with a lowercase tag, so keep only those.
fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    otp_root: &Path,
    extra_env: &[(&str, &str)],
) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn mnesia-concurrency driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// Every concurrency / isolation / explicit-lock probe in the stable driver
/// produces a byte-identical result on DREAM (`dreamvm escript` -- real
/// `mnesia.beam` over DREAM's ETS + scheduler) and OTP 29.0.1 (`escript`). OTP
/// runs live as a sanity gate; a baseline drift fails loudly.
///
/// This proves the locker's read-your-writes semantics, explicit lock grants,
/// the transaction-vs-dirty isolation boundary, and lock-free concurrent
/// transactions all carry through DREAM's multi-process delivery. (The
/// *contended* multi-writer path is the separate `#[ignore]`d test below.)
#[test]
fn dream_mnesia_concurrency_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_concurrency_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_script("mnesia-conc", STABLE_DRIVER);

    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root, &[]);
    assert!(
        otp_lines.len() >= 14,
        "sanity: OTP 29.0.1 mnesia-concurrency driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root, &[]);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM mnesia concurrency/isolation/lock result diverged from OTP 29.0.1 \
         (a divergence routes into the DREAM ETS / BIF / scheduler layer, never mnesia.beam)"
    );
}

/// Contended multi-writer transactions serialize byte-identically to OTP under
/// multiple schedulers (pinned via `DREAM_SCHEDULERS=2`): `N` transactions each
/// increment one write-locked key, so a correct VM commits all `N`
/// (`workers_done == N`, final value `N`).
///
/// This previously WEDGED under >=2 schedulers (some transactions never
/// completed, `workers_done < N`). The 2026-06-29 root-cause investigation found
/// it was NOT a cross-scheduler wakeup gap -- the bare-`receive` wakeup fires
/// correctly (pinned by `dreamvm-sched`'s `cross_sched_bare_receive_wakeup` test).
/// The wedge was steal-on-idle process MIGRATION breaking per-sender-pair message
/// FIFO: a transaction process migrating between scheduler tables mid-protocol had
/// its inbound messages split across the old home's forward-on-miss and the new
/// home's direct route, reordering them and corrupting the `mnesia_locker`/
/// `mnesia_tm` handshake.
///
/// Fixed for v0.6 by the ADR-0022 placement-only bridge: `dreamvm-sched`'s
/// `steal_enabled` defaults OFF, disabling migration on every path that shares it
/// (including this `dreamvm escript` path), so the runtime distributes load by
/// placement and FIFO holds. The proper fix is ADR-0022's decoupled per-process
/// delivery, after which migration re-enables and stays FIFO-safe. The test is now
/// part of the battery (no longer `#[ignore]`d).
#[test]
fn dream_mnesia_contended_txn_cross_scheduler_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let script = write_script("mnesia-contended", CONTENDED_DRIVER);

    // OTP sanity: every contended transaction commits, counter reaches N (=40).
    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root, &[]);
    assert_eq!(
        otp_lines,
        vec![
            "workers_done|40".to_string(),
            "counter_final|[{cnt,c,40}]".to_string(),
        ],
        "sanity: OTP 29.0.1 did not serialize all 40 contended transactions: {otp_lines:?}"
    );

    // DREAM, pinned to 2 schedulers so the cross-scheduler path is deterministic.
    let dream_lines = run_driver(
        &dream_bin(),
        &["escript"],
        &script,
        &otp_root,
        &[("DREAM_SCHEDULERS", "2")],
    );
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM contended-mnesia-transaction result diverged from OTP 29.0.1: some \
         transactions wedged in the locker lock-grant receive (cross-scheduler \
         wakeup loss) -- see ## mnesia backlog"
    );
}
