//! Differential contract-lock for `erlang:is_alive/0` on a non-distributed
//! node, run through the `dreamvm` binary against OTP-29's own `escript`.
//!
//! ## The contract
//!
//! OTP's `is_alive/0` is
//!
//! ```erlang
//! is_alive() -> erlang:node() =/= nonode@nohost orelse
//!               erts_internal:dynamic_node_name().
//! ```
//!
//! (`erts/preloaded/src/erlang.erl`). The second clause matters: a *dynamic*
//! node -- one that has enabled dynamic naming (`net_kernel` calls
//! `erts_internal:dynamic_node_name(true)`) but has not yet been assigned a
//! concrete name by its peer -- reports `is_alive() =:= true` even though
//! `node() =:= nonode@nohost` still holds.
//!
//! ## What this guards (and what it does not)
//!
//! DREAM's `bif_is_alive` is derived from the same node-identity sources
//! `node/0` and `erts_internal:dynamic_node_name/0` read. This battery pins the
//! whole truth table (baseline non-distributed, dynamic-name enabled,
//! dynamic-name cleared) so `is_alive/0` tracks OTP across the toggle and cannot
//! silently drift -- e.g. if a future change breaks the `orelse` clause, swaps
//! the BIF back to a parallel flag that stops tracking node identity, or the
//! `node/0` / `dynamic_node_name/0` path regresses.
//!
//! It is a regression guard, not a bug reproduction: the toggle above is the
//! only escript-reachable state, and DREAM already matches OTP here (the old
//! flag-based `is_alive/0` tracked the dynamic-name flag in lockstep, so this
//! passes on both the old and new implementation). The divergence the parity
//! register anticipated -- a live node name seeded without the gate flag -- is
//! not reachable from an escript, so no escript differential can exhibit it;
//! the code change that removes that latent fragility is a
//! correctness-by-construction hardening, verified behavior-preserving here.
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed (CI without
//! `mise install`).

mod support;

use support::{
    TempFile, executable_tempfile, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Probe body: read `is_alive/0`, `node/0` and `erts_internal:dynamic_node_name/0`
/// across the three distribution states an escript can reach without a peer --
/// baseline non-distributed, dynamic-name enabled, dynamic-name cleared.
///
/// `dynamic_node_name(true)` is exactly the internal switch `net_kernel` flips
/// for a dynamic node before its name is assigned; it leaves `node/0` at
/// `nonode@nohost`, so the only thing that must move is `is_alive/0`.
const PROBE_BODY: &str = r#"
    Pr = fun(K, V) -> io:format("~s|~p~n", [K, V]) end,
    %% --- baseline: a plain non-distributed node ---
    Pr("base_is_alive", is_alive()),
    Pr("base_node", node()),
    Pr("base_dyn", erts_internal:dynamic_node_name()),
    %% --- dynamic naming enabled, no name assigned yet ---
    ok = erts_internal:dynamic_node_name(true),
    Pr("dyn_is_alive", is_alive()),
    Pr("dyn_node", node()),
    Pr("dyn_dnn", erts_internal:dynamic_node_name()),
    %% --- dynamic naming cleared again ---
    ok = erts_internal:dynamic_node_name(false),
    Pr("off_is_alive", is_alive()),
    Pr("off_dnn", erts_internal:dynamic_node_name()),
    ok.
"#;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("is-alive-dyn", ".escript", src)
}

/// DREAM's `is_alive/0` truth table must equal OTP-29's, line for line, on a
/// non-distributed node across the dynamic-naming toggle.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_is_alive_matches_otp_dynamic_node() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe_escript();

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));

    // Sanity: the oracle actually exercised the `orelse dynamic_node_name()`
    // clause -- alive while the node name is still `nonode@nohost`. Guards a
    // silently-empty or shifted oracle.
    assert!(
        otp.iter().any(|l| l == "base_is_alive|false"),
        "OTP sanity: a plain non-distributed node is not alive; got:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "dyn_is_alive|true"),
        "OTP sanity: a dynamic-named node is alive even at nonode@nohost; \
         got:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "dyn_node|nonode@nohost"),
        "OTP sanity: dynamic naming leaves node/0 at nonode@nohost; got:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "off_is_alive|false"),
        "OTP sanity: clearing dynamic naming drops is_alive back to false; \
         got:\n{otp:#?}"
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));

    assert_eq!(
        dream, otp,
        "DREAM is_alive/0 diverged from OTP-29 across the dynamic-naming toggle \
         (non-distributed).\n--- DREAM ---\n{dream:#?}\n--- OTP ---\n{otp:#?}"
    );
}
