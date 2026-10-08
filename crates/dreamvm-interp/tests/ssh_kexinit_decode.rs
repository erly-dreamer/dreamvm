//! ssh interop regression guard: DREAM must decode a FOREIGN (OTP/OpenSSH)
//! daemon's SSH_MSG_KEXINIT byte-faithfully.
//!
//! Reproduces OTP's `ssh_message:decode/1` -> `decode_kex_init/3`
//! (lib/ssh/src/ssh_message.erl, macros from lib/ssh/src/ssh.hrl) verbatim on a
//! real OTP 29.0.5 `ssh:daemon` first-KEXINIT payload captured off a loopback
//! socket. The original report attributed an `error:badarg` to
//! `ssh_transport:handle_packet_part` when a DREAM ssh CLIENT parsed an OTP
//! server's KEXINIT (DREAM<->DREAM agreed). That handler wraps both
//! `handle_packet_part` AND the inner `ssh_message:decode` in one `try/catch`
//! (ssh_connection_handler.erl:1166-1184), so a decode-side raise surfaces with
//! the outer frame's MFA.
//!
//! This fixture isolates the decode to a hermetic, deterministic call and
//! proves it is byte-correct: DREAM decodes OTP's exact KEXINIT bytes -- the
//! long post-quantum (`mlkem768x25519-sha256`) + strict-kex (`kex-strict-s`)
//! name-lists, the 128-bit `Cookie` integer segment, the
//! `binary:split(.., [global])` name-list parse with empty trailing language
//! lists, the trailing boolean + reserved uint32 -- to the SAME 14-tuple OTP
//! returns (`{ssh_msg_kexinit, Cookie, KexAlgs, ...}`, verified in `erl`).
//!
//! Run via the scheduler (`run_scheduled`): the decode tail-calls a local
//! closure into `lists:foldr/3` (a cross-module closure apply), which the
//! single-process `Vm::call` path cannot resolve because `call_function` does
//! not seed the process module table. The scheduler path -- the one the live
//! ssh client actually uses -- populates it.
//!
//! The fixture (`ssh_kexinit_decode.beam`, compiled from
//! `sources/ssh_kexinit_decode.erl` against the mise-pinned OTP 29.0.5) is a
//! real `.beam` per ADR 0008.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

/// Build an atom `Term` from a name (test-local helper).
fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn harness() -> Harness {
    let mut h = Harness::new();
    // bin_to_list/1 is OTP's public BEAM wrapper over binary_to_list/1.
    // The lexical provider supplies the primitive, so load its real wrapper.
    h.load_fixture("otp/binary")
        .expect("pinned binary wrapper loads");
    h.load_fixture("ssh_kexinit_decode")
        .expect("ssh_kexinit_decode.beam must load");
    h
}

/// The decode must not raise; it must return the 14-element kexinit tuple
/// shaped exactly as OTP 29.0.5 returns it.
#[test]
fn otp_kexinit_decodes_to_otp_shaped_14_tuple() {
    let h = harness();
    let result = h.run_scheduled_etf("ssh_kexinit_decode", "decode_otp_kexinit", &[]);
    let term = match result.result.map(portable) {
        Ok(t) => t,
        Err(e) => panic!(
            "decode_otp_kexinit raised {e:?}; OTP 29.0.5 decodes these exact \
             KEXINIT bytes to a 14-tuple without error"
        ),
    };
    let Term::Tuple(elems) = &term else {
        panic!("expected a 14-tuple, got {:?}", &term);
    };
    // tag + cookie + 10 name-lists + bool + uint32.
    assert_eq!(elems.len(), 14, "kexinit tuple arity: DREAM vs OTP 14");
    // element 1 (index 0): the record tag atom `ssh_msg_kexinit`.
    assert_eq!(
        elems[0],
        atom("ssh_msg_kexinit"),
        "record tag atom mismatch"
    );
    // element 13 (index 12): first_kex_packet_follows boolean -> OTP `false`.
    assert_eq!(
        elems[12],
        atom("false"),
        "first_kex_packet_follows: DREAM vs OTP false"
    );
    // element 14 (index 13): reserved uint32 -> OTP `0`.
    assert_eq!(elems[13], integer(0_i64), "reserved uint32: DREAM vs OTP 0");
}

/// The kex_algorithms name-list (element 3) must parse to OTP's 14 names.
#[test]
fn otp_kexinit_kex_name_list_has_14_entries() {
    let h = harness();
    let result = h.run_scheduled_etf("ssh_kexinit_decode", "name_list_count", &[]);
    let got = result
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("name_list_count raised {e:?}"));
    assert_eq!(
        got,
        integer(14_i64),
        "kex_algorithms count: DREAM {got:?} vs OTP 14"
    );
}
