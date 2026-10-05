//! Conversion-BIF differential oracle test (ADR 0008).
//!
//! Drives the identity-term <-> charlist conversion BIFs end-to-end through
//! the interpreter via a real `.beam` fixture and asserts DREAM's output
//! matches OTP 29.0.5.
//!
//! # Discipline under test: the dense channel number
//!
//! OTP prints the node "channel number" as the FIRST field of the textual
//! pid / ref / port form (`<C.X.Y>` / `#Ref<C....>` / `#Port<C.N>`). Per
//! `erts/emulator/beam/erl_node_container_utils.h` `dist_entry_channel_no`:
//! a term that belongs to the local node prints channel `0`
//! (`ERST_INTERNAL_CHANNEL_NO`); a remote node prints `atom_val(sysname)` --
//! the dense atom-table index of the node-name atom. DREAM's process-wide,
//! append-only atom registry supplies that index. The conversion BIFs use `0`
//! for local terms and the node atom's packed index for remote terms.
//!
//! # Why this fixture only exercises LOCAL terms
//!
//! The remote-channel value is the per-VM-instance atom-table index of the
//! node atom; it is NOT portable across VM instances, so a fixed golden
//! string would be meaningless. Worse, OTP itself raises `badarg` for
//! `list_to_pid("<1.2.3>")` when no dist entry exists at channel 1
//! (`bif.c` `list_to_pid_1` -> `erts_channel_no_to_dist_entry` returns NULL),
//! so a self-contained `.beam` cannot parse a remote-channel identity without
//! a live peer. The process edge differential additionally exercises selected
//! formatting of remote identities and rejects their disconnected channels,
//! plus wrapping numeric fields and NUL-terminated bounded byte lists.
//!
//! This oracle locks in the LOCAL contract (channel == 0) plus the
//! `list_to_X(X_to_list(T)) == T` round-trip, both of which are fully
//! deterministic and OTP-portable.
//!
//! OTP source: `erts/emulator/beam/bif.c` (`pid_to_list_1`, `list_to_pid_1`,
//! `list_to_ref_1`, `list_to_port_1`), `erl_node_container_utils.h`
//! (`dist_entry_channel_no`). OTP version: 29.0.5.

use dreamvm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Boot a fresh VM with the conversion-BIF oracle fixture loaded.
fn build_vm() -> Vm {
    let mut vm = Vm::new();
    // Oversized identity inputs use the genuine OTP lists:duplicate/2 wrapper.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(vec![
        otp.app_ebin("stdlib").expect("pinned OTP stdlib code path"),
    ]));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("conv_bif_oracle"))
        .expect("conv_bif_oracle.beam must load");
    vm
}

/// Run `conv_bif_oracle:F/0` and return the result term.
fn run(vm: &mut Vm, fun: &str) -> EtfTerm {
    selected_value::into_etf(
        vm.run_scheduled("conv_bif_oracle", fun, &[])
            .unwrap_or_else(|e| panic!("conv_bif_oracle:{fun}/0 failed: {e:?}")),
    )
}

/// Collect a DREAM charlist (proper list of small integers) into a String.
fn charlist_to_string(t: &EtfTerm) -> String {
    let mut s = String::new();
    let elements = match t {
        EtfTerm::Nil => return s,
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
        _ => panic!("expected charlist, got {t:?}"),
    };
    for element in elements {
        let codepoint = selected_value::etf_int(element)
            .unwrap_or_else(|| panic!("expected codepoint, got {element:?}"));
        assert!((0..=0x10FFFF).contains(&codepoint));
        s.push(char::from_u32(codepoint as u32).expect("valid codepoint"));
    }
    s
}

/// Extract an atom name from a DREAM term.
fn as_atom(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        _ => panic!("expected atom term, got {t:?}"),
    }
}

/// `pid_to_list(self())` -- the local channel number is the dense `0`.
///
/// OTP 29.0.5: e.g. `<0.10.0>`. The id/serial are scheduler-assigned and
/// not portable, but the leading channel field is deterministically `0` for
/// any local pid (`dist_entry_channel_no` -> `ERST_INTERNAL_CHANNEL_NO`).
#[test]
fn pid_to_list_self_uses_dense_local_channel_zero() {
    let mut vm = build_vm();
    let s = charlist_to_string(&run(&mut vm, "pid_to_list_self_channel"));
    assert!(
        s.starts_with("<0."),
        "local pid must print the dense channel 0 as `<0.`, got {s:?}"
    );
    assert!(
        s.ends_with('>'),
        "pid_to_list output must be the `<C.X.Y>` form, got {s:?}"
    );
    // Shape check: exactly three dot-separated numeric fields inside `<...>`.
    let inner = s.trim_start_matches('<').trim_end_matches('>');
    let fields: Vec<&str> = inner.split('.').collect();
    assert_eq!(fields.len(), 3, "expected `<C.X.Y>`, got {s:?}");
    assert_eq!(fields[0], "0", "local channel must be 0, got {s:?}");
    for f in &fields {
        assert!(
            f.chars().all(|c| c.is_ascii_digit()),
            "every field must be numeric, got {s:?}"
        );
    }
}

/// `pid_to_list(list_to_pid("<0.42.0>"))` round-trips byte-for-byte.
///
/// OTP 29.0.5: `<0.42.0>`.
#[test]
fn pid_canonical_roundtrips_to_otp_form() {
    let mut vm = build_vm();
    assert_eq!(
        charlist_to_string(&run(&mut vm, "pid_roundtrip_canonical")),
        "<0.42.0>",
        "list_to_pid -> pid_to_list must round-trip the canonical local form"
    );
}

/// `ref_to_list(list_to_ref("#Ref<0.1.0.3>"))` round-trips byte-for-byte.
///
/// The middle printed word is the internal word-one scheduler field; zero
/// keeps this real fixture valid under the runner's fixed one-scheduler total.
/// OTP 29.0.5: `#Ref<0.1.0.3>`.
#[test]
fn ref_canonical_roundtrips_to_otp_form() {
    let mut vm = build_vm();
    assert_eq!(
        charlist_to_string(&run(&mut vm, "ref_roundtrip_canonical")),
        "#Ref<0.1.0.3>",
        "list_to_ref -> ref_to_list must round-trip the canonical local form"
    );
}

/// `port_to_list(list_to_port("#Port<0.5>"))` round-trips byte-for-byte.
///
/// OTP 29.0.5: `#Port<0.5>`.
#[test]
fn port_canonical_roundtrips_to_otp_form() {
    let mut vm = build_vm();
    assert_eq!(
        charlist_to_string(&run(&mut vm, "port_roundtrip_canonical")),
        "#Port<0.5>",
        "list_to_port -> port_to_list must round-trip the canonical local form"
    );
}

/// A live local ref survives `ref_to_list` -> `list_to_ref` unchanged.
///
/// OTP 29.0.5: `true`. This proves the dense-index forward/inverse pair is
/// self-consistent on a real `make_ref()` term (id words reversed on print,
/// restored on parse).
#[test]
fn ref_make_ref_roundtrips_to_equal_term() {
    let mut vm = build_vm();
    assert_eq!(
        as_atom(&run(&mut vm, "ref_roundtrip_make_ref")),
        "true",
        "list_to_ref(ref_to_list(make_ref())) must equal the original ref"
    );
}

/// A live local pid survives `pid_to_list` -> `list_to_pid` unchanged.
///
/// OTP 29.0.5: `true`.
#[test]
fn pid_self_roundtrips_to_equal_term() {
    let mut vm = build_vm();
    assert_eq!(
        as_atom(&run(&mut vm, "pid_roundtrip_self")),
        "true",
        "list_to_pid(pid_to_list(self())) must equal the original pid"
    );
}

/// The parser boundary is the same bounded proper byte-list boundary OTP's
/// `intlist_to_buf` enforces; binaries and permissive Unicode strings are not
/// alternate inputs to these BIFs.
#[test]
fn identity_text_parsers_match_otp_strict_input_contract() {
    let mut vm = build_vm();
    assert_eq!(
        as_atom(&run(&mut vm, "strict_identity_inputs")),
        "true",
        "all strict input-boundary cases must agree with OTP"
    );
}

/// Exercise local reference word counts, scheduler bounds, marker precedence,
/// five-word truncation, and bad-pid-reference rejection through real BEAM
/// bytecode rather than only constructed Rust terms.
#[test]
fn list_to_ref_matches_otp_local_shape_and_marker_semantics() {
    let mut vm = build_vm();
    assert_eq!(
        as_atom(&run(&mut vm, "strict_local_ref_semantics")),
        "true",
        "local list_to_ref semantics must agree with OTP"
    );
}
