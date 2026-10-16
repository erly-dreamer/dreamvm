//! Pinned OTP accepts nonnegative EXPORT_EXT arities wider than one byte.
//! Safe decoding observes the active code index, not merely a trusted stub.

use super::decode_nif_external_term_selected;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_traits::{ExportLookup, NifCallTermDocument, NifLoadFunKind, NifLoadTermNodeKind};
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use std::sync::{Arc, Mutex};

type Export = (Atom, Atom, u32);

#[derive(Default)]
struct Exports {
    active: Mutex<Vec<Export>>,
    staged: Mutex<Vec<Export>>,
}

impl ExportLookup for Exports {
    fn is_exported(&self, _: &Atom, _: &Atom, _: u32) -> bool {
        false
    }

    fn is_etf_export_entry_active(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.active
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry == &(module.clone(), function.clone(), arity))
    }

    fn stage_etf_export_entries(&self, entries: &[Export]) {
        self.staged.lock().unwrap().extend_from_slice(entries);
    }

    fn register_module_exports(&self, _: &Atom, _: &[(Atom, u32)]) {}
}

fn export(module: &str, function: &str, arity: &[u8]) -> Vec<u8> {
    let mut bytes = vec![131, 113];
    for name in [module, function] {
        let len = u8::try_from(name.len()).unwrap();
        bytes.extend_from_slice(&[119, len]);
        bytes.extend_from_slice(name.as_bytes());
    }
    bytes.extend_from_slice(arity);
    bytes
}

fn nested(bytes: &[u8]) -> Vec<u8> {
    let mut tuple = vec![131, 104, 1];
    tuple.extend_from_slice(&bytes[1..]);
    tuple
}

fn assert_export(value: &Arc<NifCallTermDocument>, module: &str, function: &str, arity: u32) {
    let NifCallTermDocument::Bounded { document, node } = value.as_ref() else {
        panic!("ETF decoding retains a bounded document")
    };
    let Some(NifLoadTermNodeKind::Fun(header)) = document.kind(*node) else {
        panic!("EXPORT_EXT retains a fun header")
    };
    assert_eq!(header.kind, NifLoadFunKind::External);
    assert_eq!(header.module.as_str(), module);
    assert_eq!(header.function.as_str(), function);
    assert_eq!(header.arity, arity);
    assert_eq!(header.env_len, 0);
}

#[test]
fn selected_nif_export_preserves_wide_arity_at_root_and_nested_with_exact_used() {
    let module = "nif_wide_export_module";
    let function = "nif_wide_export_function";
    // external.c accepts a nonnegative small integer then passes it to the
    // unsigned-int export key. OTP re-encodes these as 256, 0 and 256.
    for (wire_arity, arity) in [
        (&[98, 0, 0, 1, 0][..], 256),
        (&[110, 5, 0, 0, 0, 0, 0, 1][..], 0),
        (&[110, 5, 0, 0, 1, 0, 0, 1][..], 256),
    ] {
        let wide = export(module, function, wire_arity);
        for is_nested in [false, true] {
            let atoms = AtomTable::default();
            let domain = VmIdentityDomain::new();
            let exports = Exports::default();
            let mut bytes = if is_nested {
                nested(&wide)
            } else {
                wide.clone()
            };
            let used = bytes.len();
            bytes.extend_from_slice(&[255, 0, 131]);
            let (value, actual_used) =
                decode_nif_external_term_selected(&bytes, false, &atoms, Some(&exports), &domain)
                    .expect("OTP accepts the complete export arity before narrowing its key");
            assert_eq!(actual_used, used);
            let value = if is_nested {
                assert_eq!(value.tuple_arity(), Some(1));
                value.tuple_field(0).unwrap()
            } else {
                value
            };
            assert_export(&value, module, function, arity);
            assert!(atoms.existing(module).is_some());
            assert!(atoms.existing(function).is_some());
            assert_eq!(
                *exports.staged.lock().unwrap(),
                vec![(Atom::known(module), Atom::known(function), arity)]
            );
            assert!(exports.active.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn selected_nif_safe_export_requires_active_entry_instead_of_staged_stub() {
    let atoms = AtomTable::default();
    let domain = VmIdentityDomain::new();
    let exports = Exports::default();
    let module = "nif_safe_export_module";
    let function = "nif_safe_export_function";
    let wide = export(module, function, &[98, 0, 0, 1, 0]);
    assert!(
        decode_nif_external_term_selected(&wide, true, &atoms, Some(&exports), &domain).is_none()
    );
    assert!(atoms.existing(module).is_none());
    assert!(atoms.existing(function).is_none());
    assert!(exports.staged.lock().unwrap().is_empty());

    atoms.intern(module).unwrap();
    atoms.intern(function).unwrap();
    assert!(
        decode_nif_external_term_selected(&wide, true, &atoms, Some(&exports), &domain).is_none()
    );
    let _ = decode_nif_external_term_selected(&wide, false, &atoms, Some(&exports), &domain)
        .expect("trusted decode stages an export stub");
    assert!(
        decode_nif_external_term_selected(&wide, true, &atoms, Some(&exports), &domain).is_none()
    );
    // OTP exposes that stub to safe decoding after a real code-index flip.
    *exports.active.lock().unwrap() = std::mem::take(&mut *exports.staged.lock().unwrap());
    for bytes in [&wide, &nested(&wide)] {
        assert!(
            decode_nif_external_term_selected(bytes, true, &atoms, Some(&exports), &domain)
                .is_some()
        );
    }
    assert!(exports.staged.lock().unwrap().is_empty());

    atoms.intern("erlang").unwrap();
    atoms.intern("length").unwrap();
    let builtin = export("erlang", "length", &[97, 1]);
    let (value, used) = decode_nif_external_term_selected(&builtin, true, &atoms, None, &domain)
        .expect("safe decode accepts an existing builtin without a registry");
    assert_eq!(used, builtin.len());
    assert_export(&value, "erlang", "length", 1);
}

#[test]
fn selected_nif_export_rejects_invalid_arity_and_truncation_without_export_publication() {
    for arity in [
        &[98, 255, 255, 255, 255][..],
        &[70, 0, 0, 0, 0, 0, 0, 0, 0][..],
    ] {
        for is_nested in [false, true] {
            let atoms = AtomTable::default();
            let domain = VmIdentityDomain::new();
            let exports = Exports::default();
            let bytes = export(
                "nif_invalid_export_module",
                "nif_invalid_export_function",
                arity,
            );
            let bytes = if is_nested { nested(&bytes) } else { bytes };
            assert!(
                decode_nif_external_term_selected(&bytes, false, &atoms, Some(&exports), &domain)
                    .is_none()
            );
            assert!(exports.staged.lock().unwrap().is_empty());
            assert!(exports.active.lock().unwrap().is_empty());
        }
    }
    // OTP's sizing pass rejects truncation before any atom admission. A
    // syntactically complete negative/float arity can intern atoms before its
    // semantic rejection, so that stronger guarantee does not apply above.
    for safe in [false, true] {
        let atoms = AtomTable::default();
        let domain = VmIdentityDomain::new();
        let exports = Exports::default();
        let bytes = export(
            "nif_truncated_export_module",
            "nif_truncated_export_function",
            &[98, 0, 0, 1],
        );
        assert!(
            decode_nif_external_term_selected(&bytes, safe, &atoms, Some(&exports), &domain)
                .is_none()
        );
        assert!(atoms.existing("nif_truncated_export_module").is_none());
        assert!(atoms.existing("nif_truncated_export_function").is_none());
        assert!(exports.staged.lock().unwrap().is_empty());
    }
}
