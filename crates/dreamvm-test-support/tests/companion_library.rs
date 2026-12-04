//! Real-OTP integration test for `OtpNodeSpec::with_companion_library`.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test companion_library
//!
//! The assertion is `code:which(erly_companion)` returning the staged
//! `.beam` path (a charlist naming the tempdir `-pa` entry, compared
//! against the fixture's `companion_dir()`) rather than the atom
//! `non_existing`. That proves the companion `.beam`
//! landed on the peer's code path at boot time without any runtime
//! `code:load_binary/3` step.

#![cfg(feature = "otp-harness")]

#[path = "support/charlist.rs"]
mod charlist;
mod support;

use charlist::charlist_to_string;

use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Open a dist connection to the fixture and issue one RPC call.
/// Returns the reply `Term` or panics on timeout.
fn rpc_call(
    fixture: &OtpFixture,
    local_short: &str,
    module: Atom,
    function: Atom,
    args: Term,
) -> Term {
    let identity = fixture.local_identity(local_short);
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = erly_dist::blocking::connect(&identity, &peer, fixture.cookie(), &opts)
        .expect("dist connect");
    let caller = LocalCaller::try_from(&identity).expect("nonzero creation from local_identity");
    let mut rpc = Rpc::new(caller, false);

    let (pending_id, msg) = rpc.call(module, function, args);
    conn.send(msg).expect("send RPC message");

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        assert!(now < deadline, "RPC timed out waiting for reply");
        let remaining = deadline.saturating_duration_since(now);
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("poll");
        for ev in events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return reply,
            Status::Pending => continue,
            Status::Unknown => panic!("connection dropped before reply"),
        }
    }
}

#[test]
fn companion_loaded_on_code_path_at_boot() {
    let spec = OtpNodeSpec::new("companion_lib_test").with_companion_library();
    let Some(fixture) = support::started_or_skip(OtpFixture::start(&spec), "companion_library")
    else {
        return;
    };

    // code:which/1 returns the staged `.beam` path as a charlist when the
    // module resolves on the code path, or the atom `non_existing` when
    // absent.
    let reply = rpc_call(
        &fixture,
        "companion_probe",
        Atom::known("code"),
        Atom::known("which"),
        Term::List {
            elements: vec![Term::Atom(Atom::known("erly_companion"))],
            tail: Box::new(Term::Nil),
        },
    );

    // code:which/1 returns the atom `non_existing` when the module is
    // absent, or a charlist (List of SmallInteger codepoints) for the
    // `.beam` file path when loaded.  Any other atom (`preloaded`,
    // `cover_compiled`) is not expected here.
    match &reply {
        Term::Atom(a) if a.as_str() == "non_existing" => {
            panic!(
                "erly_companion was not on the peer's code path; \
                 code:which/1 returned `non_existing` -- \
                 with_companion_library did not work"
            );
        }
        Term::List { .. } => {
            // Charlist path -- the module is on the code path.
            let staged = fixture
                .companion_dir()
                .expect("the fixture staged a companion library")
                .join("erly_companion.beam");
            assert_eq!(
                charlist_to_string(&reply),
                staged.to_string_lossy(),
                "code:which(erly_companion) must name the staged .beam"
            );
        }
        other => panic!("code:which(erly_companion) returned unexpected reply: {other:?}"),
    }
}
