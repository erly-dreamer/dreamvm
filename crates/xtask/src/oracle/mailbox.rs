//! `gen-mailbox-oracle` subcommand: spot-check the committed mailbox oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-mailbox/tests/oracles/mailbox_oracle.toml`)
//! is curated by the maintainer and verified against OTP 28.3. This command
//! does NOT regenerate the file from scratch; per ADR 0008 the oracle is the
//! committed proof and is updated only via a deliberate regeneration when the
//! OTP version is bumped. Consistent with the sibling generators (ets, maps,
//! lists, process, ...), this command is a live spot-checker: it drives
//! `erl -noshell` per scenario and asserts the captured output matches the
//! behaviour the committed oracle encodes.
//!
//! # Why this is differential, not model-based
//!
//! BEAM's selective-receive save-pointer behaviour IS observable from a plain
//! headless node -- no internal introspection is needed. The save pointer
//! manifests in the order messages emerge from a sequence of `receive`
//! expressions and, crucially, in the rescan-from-head behaviour after a
//! `receive ... after` timeout. Each scenario below encodes the state machine
//! purely in Erlang `receive` clauses and observes which message comes out in
//! which order. That output is the differential oracle the unit/oracle tests
//! mirror.
//!
//! # Spot-checks (each one drives a real `erl -noshell` node)
//!
//! 1. FIFO: send 1,2,3 to self; three bare receives consume in arrival order
//!    -> `1 2 3`.
//! 2. Selective skip: send 1,2,3; receive the first even (2); two bare
//!    receives drain the survivors in order -> `2 1 3`.
//! 3. Save-pointer reset on consume: send 1,2,3,4; receive first even (2),
//!    then first odd from the survivors restarts at the head (1), then drain
//!    -> `2 1 3 4`.
//! 4. Timeout rescan (the `erts_msgq_set_save_first` path): send 1,2; a
//!    selective receive for an absent term times out; the next bare receive
//!    must rescan from the head and see the skipped pre-timeout messages
//!    -> `timed_out 1 2`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_mailbox_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // 1. FIFO: bare receives consume in arrival order.
    let fifo = "Self = self(), \
                Self ! 1, Self ! 2, Self ! 3, \
                receive A -> ok end, \
                receive B -> ok end, \
                receive C -> ok end, \
                io:format(\"~p ~p ~p~n\", [A, B, C]), halt(0).";
    run_spot_check("fifo", fifo, "1 2 3", &otp_version)?;

    // 2. Selective skip: first even is 2, then survivors drain in order.
    let selective = "Self = self(), \
                     Self ! 1, Self ! 2, Self ! 3, \
                     receive X when X rem 2 =:= 0 -> ok end, \
                     receive Y -> ok end, \
                     receive Z -> ok end, \
                     io:format(\"~p ~p ~p~n\", [X, Y, Z]), halt(0).";
    run_spot_check("selective-skip", selective, "2 1 3", &otp_version)?;

    // 3. Save-pointer reset on consume: after consuming the even (2), the odd
    //    scan restarts from the head and finds 1; survivors 3,4 drain in order.
    let reset = "Self = self(), \
                 Self ! 1, Self ! 2, Self ! 3, Self ! 4, \
                 receive E when E rem 2 =:= 0 -> ok end, \
                 receive O when O rem 2 =/= 0 -> ok end, \
                 receive R1 -> ok end, \
                 receive R2 -> ok end, \
                 io:format(\"~p ~p ~p ~p~n\", [E, O, R1, R2]), halt(0).";
    run_spot_check("save-ptr-reset", reset, "2 1 3 4", &otp_version)?;

    // 4. Timeout rescan: a selective receive that times out must reset the
    //    save pointer so the next receive rescans from the head and sees the
    //    pre-timeout messages. This is the F-0004 (reset_save) behaviour.
    let timeout = "Self = self(), \
                   Self ! 1, Self ! 2, \
                   R0 = receive 99 -> got99 after 50 -> timed_out end, \
                   receive A -> ok end, \
                   receive B -> ok end, \
                   io:format(\"~p ~p ~p~n\", [R0, A, B]), halt(0).";
    run_spot_check("timeout-rescan", timeout, "timed_out 1 2", &otp_version)?;

    eprintln!(
        "gen-mailbox-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - FIFO self-send [1,2,3] consumed in arrival order\n\
         - selective skip returns first even, survivors drain in order\n\
         - save pointer resets to head after a consume\n\
         - receive-after timeout rescans pre-timeout messages from the head"
    );
    eprintln!("gen-mailbox-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-mailbox-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-mailbox/tests/oracles/mailbox_oracle.toml and the \
         provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(
    label: &str,
    expr: &str,
    expected: &str,
    otp_version: &str,
) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for {label}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{label} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "{label} spot-check failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-mailbox-oracle: {label} spot-check passed against OTP {otp_version}");
    Ok(())
}
