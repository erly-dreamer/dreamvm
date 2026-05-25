//! Real-OTP integration tests for `rizer-global-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-global-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `registered_names()` -> contains `my_global_name`.
//! - `whereis_name(my_global_name)` -> returns `Some(pid)`.
//! - `whereis_name(rizer_no_such_global_name_xyz)` -> returns `None`.
//!
//! The ephemeral node is started with an `-eval` expression that:
//! 1. Spawns a long-lived process that blocks forever on `receive`.
//! 2. Globally registers that process under `my_global_name`.
//!
//! The `global` module is part of kernel and is always started; no eval
//! is needed to start it. The spawned process blocks on `receive` so it
//! stays alive for the duration of the test; `global` cleans up the
//! registration automatically on process exit.

use std::time::Duration;

use rizer_etf::Term;
use rizer_global_blocking::{GlobalClient, GlobalClientError};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until};
use rizer_symbols::Atom;

/// The name atom used by the realotp test.
const TEST_NAME: &str = "my_global_name";

/// Eval expression that spawns a long-lived process and globally registers
/// it under `my_global_name`. The process blocks on `receive` so it stays
/// alive for the duration of the test.
///
/// The `global` module is always running (part of kernel); no start needed.
const BOOT_EVAL: &str =
    "Pid = spawn(fun() -> receive _ -> ok end end), global:register_name(my_global_name, Pid).";

fn connect_to_fixture(fixture: &OtpFixture) -> GlobalClient {
    fixture
        .connect_live_with_retry(
            "globalclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| GlobalClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.registered_names() {
                Ok(_) => SentinelStep::Ready,
                Err(GlobalClientError::NodeDown { .. })
                | Err(GlobalClientError::RpcTimeout { .. })
                | Err(GlobalClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("registered_names sentinel: {e:?}")),
            },
        )
        .expect("warmed GlobalClient within 10s")
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Poll `registered_names` until `my_global_name` appears, or until the
/// deadline elapses.
///
/// There is a race between the dist port being open (what EPMD registration
/// signals) and the `-eval` expression completing `global:register_name`.
/// Two failure shapes can appear during the window:
///
/// - `Ok(vec![])` -- global module running but the spawned process hasn't
///   registered yet.
/// - `Err(UnexpectedReply { ... {badrpc, ...} ... })` -- transient RPC
///   issue during boot. Treated as "not yet ready"; we retry.
///
/// Any other error variant (Adapter, RpcTimeout, NodeDown) propagates
/// immediately since it indicates an infrastructure fault, not a
/// transient race.
fn wait_for_test_name(live: &mut GlobalClient, budget: Duration) {
    let target = TEST_NAME;
    poll_until(
        || match live.registered_names() {
            Ok(names) => {
                if names
                    .iter()
                    .any(|n| matches!(n, Term::Atom(a) if a.as_str() == target))
                {
                    PollStep::Found(())
                } else {
                    PollStep::NotYet
                }
            }
            Err(GlobalClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("unexpected live error: {e:?}")),
        },
        budget,
    )
    .unwrap_or_else(|msg| panic!("wait_for_test_name `{target}`: {msg}"));
}

/// End-to-end test: `registered_names` / `whereis_name` against a real OTP
/// node with a known globally-registered name populated at boot.
#[test]
fn global_live_against_real_otp() {
    let spec = OtpNodeSpec::new("globaltest").eval(BOOT_EVAL);
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // Wait for the boot eval to finish registering the name globally.
    wait_for_test_name(&mut live, Duration::from_secs(5));

    let name_term = Term::Atom(atom(TEST_NAME));
    let unknown_name = Term::Atom(atom("rizer_no_such_global_name_xyz"));

    // -- whereis_name(my_global_name) -> Some(pid) --
    let pid = live
        .whereis_name(name_term.clone())
        .expect("whereis_name(my_global_name)");
    eprintln!("whereis_name(my_global_name): {pid:?}");
    assert!(
        pid.is_some(),
        "whereis_name should return Some(pid) for `{TEST_NAME}`; got None"
    );

    // -- registered_names() -> contains my_global_name --
    let names = live.registered_names().expect("registered_names");
    eprintln!("registered_names: {names:?}");
    assert!(
        names
            .iter()
            .any(|n| matches!(n, Term::Atom(a) if a.as_str() == TEST_NAME)),
        "registered_names should contain `{TEST_NAME}`; got {names:?}"
    );

    // -- whereis_name(rizer_no_such_global_name_xyz) -> None --
    let none_result = live
        .whereis_name(unknown_name)
        .expect("whereis_name(unknown)");
    eprintln!("whereis_name(unknown): {none_result:?}");
    assert!(
        none_result.is_none(),
        "whereis_name for unknown name should return None"
    );

    live.close();
}
