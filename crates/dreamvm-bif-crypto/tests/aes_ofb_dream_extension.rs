//! `aes_ofb` as the first `dream_extensions` consumer (ADR 0037).
//!
//! The generic `aes_ofb` length-alias is a DREAM *extension*: OTP 29.0.1 has no
//! provider for it. It exposes only the keyed `aes_{128,192,256}_ofb` forms and
//! rejects the generic alias at `get_init_args`' provider lookup. Verified live
//! against the `mise.toml`-pinned OTP 29.0.1:
//!
//! ```text
//! lists:member(aes_ofb, crypto:supports(ciphers)).        %% => false
//! crypto:crypto_one_time(aes_ofb, <<0:128>>, <<0:128>>, <<0:128>>, true).
//!   %% => error:{badarg,{"api_ng.c",244},"Unknown cipher"}
//! ```
//!
//! (The keyed `aes_128_ofb` etc. succeed on OTP and stay unconditional in
//! DREAM; their KATs live in cipher_mode_kat.rs / aes_unaligned_oracle.rs.)
//!
//! This file proves both halves of ADR 0037's invariant:
//!
//! - **Default VM (extension off) is OTP-faithful.** `supports(ciphers)` omits
//!   `aes_ofb`, and `crypto_one_time` / `crypto_init` reject it with the exact
//!   `{badarg,{"api_ng.c",244},"Unknown cipher"}` reason OTP raises -- not a bare
//!   `badarg`, byte-identical to the pinned build.
//! - **Extension on, `aes_ofb` resolves.** With the `dream_extensions`
//!   capability enabled on the VM, `supports(ciphers)` advertises `aes_ofb` and
//!   the generic alias encrypts to OTP's keyed `aes_128_ofb` vector (the
//!   convenience DREAM offers beyond OTP).
//!
//! The extension flag is read from the per-VM
//! `dreamvm_resources::vm_settings::VmSettings`. A default `BifTable` under no
//! installed VM reads the settings fallback, whose default is off; the
//! extension-on tests install a thread-local VM context with the flag set.

use std::sync::Arc;

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::cacerts_cache::CaCertsCache;
use dreamvm_resources::io_accounting::IoAccounting;
use dreamvm_resources::os_monitor::OsMonitorState;
use dreamvm_resources::vm_services::VmServices;
use dreamvm_resources::vm_settings::{self, VmSettings};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Result<Term, Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto BIFs are synchronous"),
    })
}

fn call(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} must be registered", args.len()));
    unwrap_term(table.dispatch(bif_ref, args))
}

fn term_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

/// Collect a proper list of atom names into a `Vec<String>`.
fn atom_list(t: &Term) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = t.clone();
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tail) => {
                if let ReprView::Atom(a) = h.view() {
                    names.push(a.atom().as_str().to_string());
                }
                cursor = tail.clone();
            }
            _ => break,
        }
    }
    names
}

/// Decode an Erlang charlist (proper list of byte-valued ints) to a `String`.
fn charlist_to_string(t: &Term) -> String {
    let mut bytes = Vec::new();
    let mut cursor = t.clone();
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tail) => {
                match h.view() {
                    ReprView::Int(n) => bytes.push(n as u8),
                    other => panic!("charlist element is not an int: {other:?}"),
                }
                cursor = tail.clone();
            }
            other => panic!("not a proper charlist: {other:?}"),
        }
    }
    String::from_utf8(bytes).expect("charlist is utf8")
}

/// Decode the crypto `{badarg, {File, Line}, Message}` reason tuple that OTP's
/// `api_ng.c` raises, into a comparable Rust triple.
fn decode_unknown_cipher_reason(e: &Exception) -> (String, (String, i64), String) {
    let ReprView::Tuple(parts) = e.value.view() else {
        panic!("expected a 3-tuple reason, got {:?}", e.value.view());
    };
    assert_eq!(parts.len(), 3, "crypto api reason is a 3-tuple");
    let tag = match parts[0].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("reason tag is not an atom: {other:?}"),
    };
    let (file, line) = match parts[1].view() {
        ReprView::Tuple(loc) if loc.len() == 2 => {
            let file = charlist_to_string(&loc[0]);
            let line = match loc[1].view() {
                ReprView::Int(n) => n,
                other => panic!("location line is not an int: {other:?}"),
            };
            (file, line)
        }
        other => panic!("location is not a 2-tuple: {other:?}"),
    };
    let message = charlist_to_string(&parts[2]);
    (tag, (file, line), message)
}

/// Install a thread-local VM context with the `dream_extensions` capability
/// enabled (ADR 0037), so the crypto BIF read path
/// (`vm_settings::with_current_or_fallback`) observes the extension on. Each
/// libtest test runs on its own thread, so this install is test-local; nextest
/// isolates each test in its own process besides.
fn install_extensions_vm(enabled: bool) {
    let settings = Arc::new(VmSettings::new());
    settings.set_dream_extensions(enabled);
    vm_settings::set_current(
        settings,
        Arc::new(VmServices::new()),
        Arc::new(CaCertsCache::default()),
        Arc::new(OsMonitorState::default()),
        Arc::new(IoAccounting::new()),
    );
}

// NIST SP 800-38A test key / IV / plaintext (as in cipher_mode_kat.rs).
const K128: &[u8] = &[
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];
const IV: &[u8] = &[
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
];
const PT: &[u8] = &[
    0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
    0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
];
// OTP 29.0.1 capture of the KEYED aes_128_ofb over (K128, IV, PT). The generic
// `aes_ofb` alias, once enabled, resolves to this by key length.
const AES_128_OFB_KAT: &str = "3b3fd92eb72dad20333449f8e83cfb4a7789508d16918f03f53c52dac54ed825";

// ---------------------------------------------------------------------------
// Default VM (extension off): OTP-faithful rejection
// ---------------------------------------------------------------------------

#[test]
fn default_vm_omits_aes_ofb_from_supports_ciphers() {
    vm_settings::clear_current(); // guarantee the off fallback, not a reused install
    let table = BifTable::new();
    let ciphers = call(&table, "supports", &[atom("ciphers")]).expect("supports(ciphers)");
    let names = atom_list(&ciphers);

    assert!(
        !names.contains(&"aes_ofb".to_string()),
        "a default VM must omit the aes_ofb extension, matching OTP 29.0.1"
    );
    // Regression guard: the gate is aes_ofb-only. The keyed forms and the other
    // generic aliases OTP DOES provide stay advertised.
    for kept in [
        "aes_128_ofb",
        "aes_192_ofb",
        "aes_256_ofb",
        "aes_cbc",
        "aes_cfb128",
    ] {
        assert!(
            names.contains(&kept.to_string()),
            "default VM must still advertise {kept}"
        );
    }
}

#[test]
fn default_vm_rejects_aes_ofb_one_time_byte_identical_to_otp() {
    vm_settings::clear_current();
    let table = BifTable::new();
    let err = call(
        &table,
        "crypto_one_time",
        &[atom("aes_ofb"), bin(K128), bin(IV), bin(PT), atom("true")],
    )
    .expect_err("a default VM must reject the aes_ofb extension");

    // Byte-identical to OTP's provider-lookup failure, not a bare `badarg`.
    assert_eq!(
        decode_unknown_cipher_reason(&err),
        (
            "badarg".to_string(),
            ("api_ng.c".to_string(), 244),
            "Unknown cipher".to_string()
        ),
        "aes_ofb rejection must match OTP 29.0.1 {{badarg,{{\"api_ng.c\",244}},\"Unknown cipher\"}}"
    );
}

#[test]
fn default_vm_rejects_aes_ofb_init_byte_identical_to_otp() {
    vm_settings::clear_current();
    let table = BifTable::new();
    let err = call(
        &table,
        "crypto_init",
        &[atom("aes_ofb"), bin(K128), bin(IV), atom("true")],
    )
    .expect_err("a default VM must reject aes_ofb in the streaming init path");

    assert_eq!(
        decode_unknown_cipher_reason(&err),
        (
            "badarg".to_string(),
            ("api_ng.c".to_string(), 244),
            "Unknown cipher".to_string()
        ),
        "crypto_init(aes_ofb) rejection must match OTP 29.0.1"
    );
}

#[test]
fn default_vm_keyed_ofb_still_works() {
    // The keyed forms are OTP-supported: they must stay unconditional.
    vm_settings::clear_current();
    let table = BifTable::new();
    let ct = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_128_ofb"),
            bin(K128),
            bin(IV),
            bin(PT),
            atom("true"),
        ],
    )
    .expect("keyed aes_128_ofb is OTP-supported and must not be gated");
    assert_eq!(hex(&term_bytes(&ct)), AES_128_OFB_KAT);
}

#[test]
fn default_vm_generic_aes_cbc_still_works() {
    // Regression: only aes_ofb is gated. The other generic aliases OTP provides
    // (aes_cbc etc.) must keep working on a default VM.
    vm_settings::clear_current();
    let table = BifTable::new();
    call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_cbc"),
            bin(K128),
            bin(IV),
            bin(&PT[..16]),
            atom("true"),
        ],
    )
    .expect("generic aes_cbc is OTP-supported and must not be gated");
}

// ---------------------------------------------------------------------------
// Extension on: aes_ofb resolves
// ---------------------------------------------------------------------------

#[test]
fn extensions_vm_advertises_aes_ofb() {
    install_extensions_vm(true);
    let table = BifTable::new();
    let ciphers = call(&table, "supports", &[atom("ciphers")]).expect("supports(ciphers)");
    let names = atom_list(&ciphers);
    assert!(
        names.contains(&"aes_ofb".to_string()),
        "with dream_extensions enabled, supports(ciphers) advertises aes_ofb"
    );
    vm_settings::clear_current();
}

#[test]
fn extensions_vm_generic_aes_ofb_matches_otp_keyed_vector() {
    install_extensions_vm(true);
    let table = BifTable::new();
    // The generic alias resolves by key length (16 -> aes_128_ofb) and must
    // produce OTP's keyed aes_128_ofb ciphertext.
    let ct = call(
        &table,
        "crypto_one_time",
        &[atom("aes_ofb"), bin(K128), bin(IV), bin(PT), atom("true")],
    )
    .expect("aes_ofb resolves under the dream_extensions capability");
    assert_eq!(hex(&term_bytes(&ct)), AES_128_OFB_KAT);

    // OFB is symmetric: decrypt round-trips.
    let round = call(
        &table,
        "crypto_one_time",
        &[
            atom("aes_ofb"),
            bin(K128),
            bin(IV),
            bin(&term_bytes(&ct)),
            atom("false"),
        ],
    )
    .expect("aes_ofb decrypt");
    assert_eq!(term_bytes(&round), PT);
    vm_settings::clear_current();
}

#[test]
fn extensions_vm_generic_aes_ofb_streaming_equals_one_shot() {
    install_extensions_vm(true);
    let table = BifTable::new();
    let state = call(
        &table,
        "crypto_init",
        &[atom("aes_ofb"), bin(K128), bin(IV), atom("true")],
    )
    .expect("aes_ofb streaming init under the extension");
    let c1 = call(&table, "crypto_update", &[state.clone(), bin(&PT[..16])]).unwrap();
    let c2 = call(&table, "crypto_update", &[state.clone(), bin(&PT[16..])]).unwrap();
    let fin = call(&table, "crypto_final", &[state]).unwrap();
    let mut out = term_bytes(&c1);
    out.extend_from_slice(&term_bytes(&c2));
    out.extend_from_slice(&term_bytes(&fin));
    assert_eq!(hex(&out), AES_128_OFB_KAT);
    vm_settings::clear_current();
}
