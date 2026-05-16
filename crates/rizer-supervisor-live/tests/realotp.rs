//! Real-OTP integration tests for `rizer-supervisor-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-supervisor-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `which_children(kernel_sup)` -> non-empty list with at least one child
//!   entry; all entries have non-undefined ids (kernel_sup is not
//!   `simple_one_for_one`).
//! - `count_children(kernel_sup)` -> specs >= 1.
//! - `get_childspec(kernel_sup, first_child_id)` -> `Some(spec)`.
//! - `get_childspec(kernel_sup, no_such_child_rizer_xyz)` -> `None`.
//!
//! The test operates against `kernel_sup`, which is always present on every
//! OTP node (started by the kernel application); no boot-eval setup is needed.
//! This avoids the need for a custom callback module and makes the test
//! self-contained.

use std::time::Duration;

use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until};
use rizer_supervisor_live::{ChildState, SupervisorLive, SupervisorLiveError};
use rizer_symbols::Atom;

fn kernel_sup_ref() -> Term {
    Term::Atom(Atom::from_utf8(b"kernel_sup").unwrap())
}

fn connect_to_fixture(fixture: &OtpFixture) -> SupervisorLive {
    fixture
        .connect_live_with_retry(
            "supclient",
            std::time::Duration::from_secs(10),
            |local, peer, cookie, opts| SupervisorLive::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_children(kernel_sup_ref()) {
                Ok(_) => SentinelStep::Ready,
                Err(SupervisorLiveError::NodeDown { .. })
                | Err(SupervisorLiveError::RpcTimeout { .. })
                | Err(SupervisorLiveError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("which_children sentinel: {e:?}")),
            },
        )
        .expect("warmed SupervisorLive within 10s")
}

fn unknown_child_id() -> Term {
    Term::Atom(Atom::from_utf8(b"no_such_child_rizer_xyz").unwrap())
}

/// End-to-end test: `which_children` / `count_children` / `get_childspec`
/// against a real OTP node's `kernel_sup`, which is always present.
///
/// `kernel_sup` is started by the kernel application on every OTP node and
/// always has at least one child. Using it as the test subject means no
/// custom callback module or boot-eval is required.
#[test]
fn supervisor_live_against_real_otp() {
    let spec = OtpNodeSpec::new("suptest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);
    let sup = kernel_sup_ref();

    // -- which_children(kernel_sup) -> non-empty list --
    // Poll to handle the transient boot race where dist is up but
    // kernel_sup hasn't registered yet.
    let children = poll_until(
        || match live.which_children(sup.clone()) {
            Ok(c) if !c.is_empty() => PollStep::Found(c),
            Ok(_) => PollStep::NotYet,
            Err(SupervisorLiveError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("which_children error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("which_children(kernel_sup): {msg}"));

    eprintln!("which_children(kernel_sup): {} entries", children.len());
    assert!(
        !children.is_empty(),
        "kernel_sup should have children; got empty list"
    );

    // kernel_sup is not simple_one_for_one, so all child ids should be Some.
    for child in &children {
        assert!(
            child.id.is_some(),
            "kernel_sup children should have non-undefined ids; got {child:?}"
        );
        eprintln!(
            "  child id={:?} state={:?} type={:?}",
            child.id, child.child, child.child_type
        );
    }

    // kernel_sup has standard supervised workers; at least one child must be
    // alive (ChildState::Pid) once boot has settled.
    assert!(
        children
            .iter()
            .any(|c| matches!(c.child, ChildState::Pid(_))),
        "kernel_sup should have at least one alive child; got {children:?}"
    );

    // -- count_children(kernel_sup) -> specs >= 1 --
    let counts = live.count_children(sup.clone()).expect("count_children");
    eprintln!("count_children(kernel_sup): {counts:?}");
    assert!(
        counts.specs >= 1,
        "count_children(kernel_sup).specs should be >= 1; got {counts:?}"
    );

    // -- get_childspec(kernel_sup, first_child_id) -> Some(spec) --
    if let Some(first_id) = &children[0].id {
        let spec_result = live
            .get_childspec(sup.clone(), first_id.clone())
            .expect("get_childspec");
        eprintln!(
            "get_childspec(kernel_sup, {:?}): {:?}",
            first_id, spec_result
        );
        assert!(
            spec_result.is_some(),
            "get_childspec for known child id should return Some(spec); got None"
        );
    }

    // -- get_childspec(kernel_sup, no_such_child_rizer_xyz) -> None --
    let not_found = live
        .get_childspec(sup, unknown_child_id())
        .expect("get_childspec(unknown)");
    eprintln!("get_childspec(unknown): {not_found:?}");
    assert!(
        not_found.is_none(),
        "get_childspec for unknown child id should return None; got {not_found:?}"
    );

    live.close();
}
