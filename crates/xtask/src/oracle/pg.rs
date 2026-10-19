//! `gen-pg-oracle` subcommand: spot-check the committed pg oracle against the
//! pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-pg/tests/oracles/pg_oracle.toml`) is
//! curated by the maintainer and verified manually against the pinned OTP. This
//! command does NOT regenerate the file from scratch; per ADR 0008, the oracle
//! is the committed proof and should only be updated via a deliberate
//! regeneration when the OTP version is bumped.
//!
//! # Why a single node is enough
//!
//! OTP's `pg` is a local-ETS module: `pg:start_link(Scope)` creates the scope
//! locally and `join` / `get_members` / `get_local_members` / `which_groups`
//! all operate on that node's ETS tables (`lib/kernel/src/pg.erl`). A live
//! single `erl` node fully exercises the read-only BIF surface DREAM mirrors;
//! no multi-node cluster is required to capture the term-level return values
//! and the error shapes. (DREAM's *client* RPC path is exercised separately by
//! `erly-pg-tokio`'s own wire-level tests against a real OTP peer.)
//!
//! # Spot-checks (each corresponds to an entry in `pg_oracle.toml`)
//!
//! 1. `get_members/2` for a joined group returns the joined pid list.
//! 2. `get_local_members/2` returns the local pid list.
//! 3. `which_groups/1` lists joined groups (atom + binary names).
//! 4. `get_members/2` with a non-atom Scope returns `[]` (no `is_atom` guard;
//!    `ets:lookup_element` badarg is caught -- `pg.erl` lines 369-375).
//! 5. `get_members/2` for an unknown group returns `[]`.
//! 6. `which_groups/1` with a non-atom Scope raises `error:function_clause`
//!    (the `when is_atom(Scope)` clause guard -- `pg.erl` line 412).
//! 7. `which_groups/1` for an unknown/never-started scope raises `error:badarg`
//!    (`ets:match` with no `try`/`catch` -- `pg.erl` lines 412-413).
//! 8. `join/3` with a non-pid/non-list arg raises `error:function_clause`.
//! 9. `join/3` with a list containing a non-pid raises `error:{nolocal, Bad}`.
//! 10. `demonitor/2` always returns `ok` (OTP 29: idempotent via data_publisher).
//!     OTP 28 returned `false` on a second call for an unknown ref; OTP 29
//!     delegates to `data_publisher:unsubscribe/2` + `flush/1` (always `ok`).

use std::path::Path;

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

/// Spot-check the committed pg oracle TOML against the pinned OTP.
///
/// Exercises the read-only `pg` surface on a single live `erl` node, which is
/// enough because OTP's `pg` keeps scope state in node-local ETS. This command
/// does not regenerate the file.
pub fn gen_pg_oracle() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;

    // Spot-check 1: get_members/2 of a joined group has the joining pid.
    let spot1 = "{ok,_} = pg:start_link(s), \
                  ok = pg:join(s, g, self()), \
                  [P] = pg:get_members(s, g), \
                  true = (P =:= self()), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 1, spot1, "ok", &otp_version)?;

    // Spot-check 2: get_local_members/2 of a joined group has the joining pid.
    let spot2 = "{ok,_} = pg:start_link(s), \
                  ok = pg:join(s, g, self()), \
                  [P] = pg:get_local_members(s, g), \
                  true = (P =:= self()), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 2, spot2, "ok", &otp_version)?;

    // Spot-check 3: which_groups/1 lists joined groups (atom + binary names).
    // Both an atom and a binary are valid group() names (group() :: term()).
    let spot3 = "{ok,_} = pg:start_link(s), \
                  ok = pg:join(s, g_atom, self()), \
                  ok = pg:join(s, <<\"g_bin\">>, self()), \
                  Gs = lists:sort(pg:which_groups(s)), \
                  Gs = lists:sort([g_atom, <<\"g_bin\">>]), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 3, spot3, "ok", &otp_version)?;

    // Spot-check 4: get_members/2 with a non-atom Scope returns [] (no guard;
    // ets:lookup_element badarg is caught -- pg.erl lines 369-375).
    let spot4 = "{ok,_} = pg:start_link(s), \
                  [] = pg:get_members(42, g), \
                  [] = pg:get_local_members(<<\"x\">>, g), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 4, spot4, "ok", &otp_version)?;

    // Spot-check 5: get_members/2 for an unknown group returns [].
    let spot5 = "{ok,_} = pg:start_link(s), \
                  [] = pg:get_members(s, no_such_group), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 5, spot5, "ok", &otp_version)?;

    // Spot-check 6: which_groups/1 with a non-atom Scope raises
    // error:function_clause (the `when is_atom(Scope)` clause guard).
    let spot6 = "{ok,_} = pg:start_link(s), \
                  {error, function_clause} = \
                    try pg:which_groups(42) catch C:E -> {C, E} end, \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 6, spot6, "ok", &otp_version)?;

    // Spot-check 7: which_groups/1 for a never-started scope raises
    // error:badarg (ets:match with no try/catch -- pg.erl lines 412-413).
    let spot7 = "{error, badarg} = \
                    try pg:which_groups(never_started) catch C:E -> {C, E} end, \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 7, spot7, "ok", &otp_version)?;

    // Spot-check 8 (Z3): join/3 with a NON-PID, NON-LIST arg misses the join/3
    // head guard (`when is_pid; is_list`) -> error:function_clause. This pins
    // the OTP truth behind the `join_non_pid_arg_raises_function_clause` oracle
    // entry; H1 fixed DREAM to match (it raised badarg before).
    let spot8 = "{ok,_} = pg:start_link(s), \
                  {error, function_clause} = \
                    try pg:join(s, g, notapid) catch C:E -> {C, E} end, \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 8, spot8, "ok", &otp_version)?;

    // Spot-check 9 (Z3): join/3 with a LIST containing a non-pid passes the
    // head guard, then ensure_local raises error:{nolocal, Bad}. (A non-local
    // PID takes the same path.) Pins the OTP truth behind the
    // `join_non_local_pid_raises_nolocal` oracle entry; H1 fixed DREAM to match.
    let spot9 = "{ok,_} = pg:start_link(s), \
                  {error, {nolocal, notapid}} = \
                    try pg:join(s, g, [notapid]) catch C:E -> {C, E} end, \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 9, spot9, "ok", &otp_version)?;

    // Spot-check 10 (Z3): demonitor/2 always returns ok in OTP 29.
    // OTP 28 returned `false` for a second call on the same ref; OTP 29
    // delegates to data_publisher:unsubscribe (idempotent) + flush/1 (always ok).
    let spot10 = "{ok,_} = pg:start_link(s), \
                   {Ref,_} = pg:monitor_scope(s), \
                   ok = pg:demonitor(s, Ref), \
                   ok = pg:demonitor(s, Ref), \
                   io:format(\"ok~n\"), halt(0).";
    run_spot_check(&workspace_root, 10, spot10, "ok", &otp_version)?;

    eprintln!(
        "gen-pg-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - get_members/2 returns joined pid list\n\
         - get_local_members/2 returns local pid list\n\
         - which_groups/1 lists atom + binary group names\n\
         - get_members/2 non-atom Scope returns []\n\
         - get_members/2 unknown group returns []\n\
         - which_groups/1 non-atom Scope raises function_clause\n\
         - which_groups/1 unknown scope raises badarg\n\
         - join/3 non-pid arg raises function_clause (H1: DREAM now matches)\n\
         - join/3 list-with-non-pid raises {{nolocal, Bad}} (H1: DREAM now matches)\n\
         - demonitor/2 always returns ok (OTP 29: idempotent via data_publisher)"
    );
    eprintln!("gen-pg-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-pg-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-pg/tests/oracles/pg_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(
    workspace_root: &Path,
    n: u32,
    expr: &str,
    expected: &str,
    otp_version: &str,
) -> Result<(), String> {
    let out = mise_in_workspace(workspace_root)
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for pg spot-check {n}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "pg spot-check {n} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "pg spot-check {n} failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-pg-oracle: spot-check {n} passed against OTP {otp_version}");
    Ok(())
}
