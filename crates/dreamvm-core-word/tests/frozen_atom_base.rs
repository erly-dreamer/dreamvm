//! Contracts for `FrozenAtomBase` and `AtomTable::with_frozen_base`:
//! - `1..=48` remain 100% invariant with `BOOTSTRAP_ATOMS` / `static_atom(...)`.
//! - Lexical bases sort `49..=N_frozen`, and sealed bases preserve admission order.
//! - Minimal `AtomTable::new()` / `with_bootstrap()` stay at 48 atoms (`0` inflation).
//! - `AtomTable::with_frozen_base(...)` starts with all `N_frozen` atoms in `O(1)` and
//!   assigns dynamic runtime atoms strictly at `>= N_frozen + 1` in admission order.

use std::sync::Arc;

use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERLANG, ATOM_ERROR, ATOM_FALSE, ATOM_INIT, ATOM_OK, ATOM_TRUE,
    ATOM_UNDEFINED, AtomLimit, AtomTable, AtomTableFull, BOOTSTRAP_ATOMS, FROZEN_ATOMS_MAGIC,
    FrozenAtomBase, FrozenAtomError, scan_beam_iff_atoms, static_atom,
};

#[test]
fn minimal_atom_table_keeps_exact_bootstrap_48_count() {
    let atoms = AtomTable::new();
    assert_eq!(atoms.count(), 48);
    assert_eq!(atoms.len(), 48);
    assert!(!atoms.is_empty());
    assert_eq!(atoms.lookup("ok"), Some(ATOM_OK));
    assert_eq!(atoms.lookup("control"), Some(48));
    assert_eq!(atoms.lookup("lists"), None);

    let dyn1 = atoms.intern("lists");
    let dyn2 = atoms.intern("alpha");
    assert_eq!(dyn1, 49);
    assert_eq!(dyn2, 50);
    assert_eq!(atoms.count(), 50);
}

#[test]
fn frozen_base_preserves_static_atoms_sorts_tail_and_interns_dynamic_after_n_frozen() {
    // Include duplicates, bootstrap names, empty atom `''`, UTF-8 symbols, and unsorted names.
    let raw_inputs = [
        "zeta", "ok", "alpha", "", "erlang", "λ_utf8", "beta", "alpha", "control", "lists",
    ];
    let base = FrozenAtomBase::from_atoms(raw_inputs).expect("valid FrozenAtomBase");
    // 48 bootstrap + 6 unique non-bootstrap ("", "alpha", "beta", "lists", "zeta", "λ_utf8") = 54.
    assert_eq!(base.len(), 54);

    for (idx0, &boot) in BOOTSTRAP_ATOMS.iter().enumerate() {
        let id = (idx0 + 1) as u32;
        assert_eq!(static_atom(boot), id);
        assert_eq!(base.get_str(id), Some(boot));
        assert_eq!(base.lookup(boot), Some(id));
    }
    assert_eq!(ATOM_OK, 1);
    assert_eq!(ATOM_ERROR, 2);
    assert_eq!(ATOM_TRUE, 3);
    assert_eq!(ATOM_FALSE, 4);
    assert_eq!(ATOM_ERLANG, 25);
    assert_eq!(ATOM_UNDEFINED, 27);
    assert_eq!(ATOM_INIT, 29);
    assert_eq!(ATOM_BADARG, 12);

    // Tail 49..=54 must be strictly lexical in UTF-8 code-unit order.
    let expected_tail = ["", "alpha", "beta", "lists", "zeta", "λ_utf8"];
    for (offset, &name) in expected_tail.iter().enumerate() {
        let id = 49 + offset as u32;
        assert_eq!(base.get_str(id), Some(name));
        assert_eq!(base.lookup(name), Some(id));
    }
    assert_eq!(base.get_str(0), None);
    assert_eq!(base.get_str(55), None);
    assert_eq!(base.lookup("nonexistent"), None);

    // Round-trip binary serialization (`from_bytes` & `from_static_bytes` layout).
    let encoded = base.to_bytes();
    assert_eq!(&encoded[0..8], &FROZEN_ATOMS_MAGIC);
    let decoded = Arc::new(FrozenAtomBase::from_bytes(&encoded).expect("round-trip valid"));
    assert_eq!(decoded.len(), 54);
    for (id, s) in base.iter() {
        assert_eq!(decoded.get_str(id), Some(s));
        assert_eq!(decoded.lookup(s), Some(id));
    }

    // Attach to `AtomTable` and verify dynamic admission order strictly >= N_frozen + 1.
    let table = AtomTable::with_frozen_base(Arc::clone(&decoded));
    assert_eq!(table.count(), 54);
    assert_eq!(table.intern("lists"), 52);
    assert_eq!(table.intern(""), 49);
    assert_eq!(table.intern("ok"), 1);
    assert_eq!(
        table.count(),
        54,
        "re-interning frozen atoms adds 0 dynamic entries"
    );

    // Frozen-only reads use the shared dense view.
    table.with_read_slice(|slice| {
        assert_eq!(slice.len(), 55);
        assert_eq!(slice[0], "");
        assert_eq!(slice[1], "ok");
        assert_eq!(slice[49], "");
        assert_eq!(slice[50], "alpha");
        assert_eq!(slice[54], "λ_utf8");
        // A frozen-only view holds no dynamic lock.
        assert_eq!(table.lookup("zeta"), Some(53));
    });

    // Dynamic runtime atoms must allocate strictly at 55, 56, 57 in exact admission order
    // (NOT lexical order!).
    let d1 = table.try_intern("zzz_first_dyn").unwrap();
    let d2 = table.try_intern("aaa_second_dyn").unwrap();
    let d3 = table.intern("mmm_third_dyn");
    assert_eq!((d1, d2, d3), (55, 56, 57));
    assert_eq!(table.count(), 57);
    assert_eq!(table.resolve(0), None);
    assert_eq!(table.resolve(55).as_deref(), Some("zzz_first_dyn"));
    assert_eq!(table.resolve(56).as_deref(), Some("aaa_second_dyn"));
    assert_eq!(table.resolve(57).as_deref(), Some("mmm_third_dyn"));
    assert_eq!(table.resolve(58), None);
    assert_eq!(
        table.with_pair_str(50, 56, |a, b| format!("{a}:{b}")),
        Some("alpha:aaa_second_dyn".to_owned())
    );

    // Verify both dense views after dynamic additions.
    table.with_read_slice(|slice| {
        assert_eq!(slice.len(), 58);
        assert_eq!(slice[50], "alpha");
        assert_eq!(slice[55], "zzz_first_dyn");
        assert_eq!(slice[56], "aaa_second_dyn");
        assert_eq!(slice[57], "mmm_third_dyn");
    });
    assert!(table.eq_str(56, "aaa_second_dyn"));
    let snap = table.snapshot_names();
    assert_eq!(snap.len(), 58);
    assert_eq!(snap[55], "zzz_first_dyn");
    assert_eq!(snap[57], "mmm_third_dyn");

    let mem = table.memory();
    assert!(mem.allocated >= mem.used && mem.used > 0);
}

#[test]
fn frozen_base_enforces_atom_limit_and_rejects_corrupt_blobs() {
    let extra: Vec<String> = (0..200).map(|i| format!("frozen_mod_{i:04}")).collect();
    let base = Arc::new(FrozenAtomBase::from_atoms(&extra).unwrap());
    assert_eq!(base.len(), 248);

    let limit = AtomLimit::from_request(8_192).unwrap();
    let table = AtomTable::with_frozen_base_and_limit(Arc::clone(&base), limit);
    let mut n = 0usize;
    while table.count() < 8_192 {
        let id = table.try_intern(&format!("dyn_{n}")).unwrap();
        assert_eq!(id as usize, 249 + n);
        n += 1;
    }
    assert_eq!(
        table.try_intern("overflow_atom"),
        Err(AtomTableFull { limit: 8_192 })
    );
    // Existing frozen and dynamic atoms still succeed when full.
    assert_eq!(
        table.try_intern("frozen_mod_0042"),
        Ok(base.lookup("frozen_mod_0042").unwrap())
    );
    assert_eq!(table.try_intern("dyn_0"), Ok(249));

    // Corrupt serialized bytes must fail validation cleanly without panicking.
    assert_eq!(
        FrozenAtomBase::from_bytes(b"short"),
        Err(FrozenAtomError::Truncated)
    );
    let mut bad_magic = base.to_bytes();
    bad_magic[0] = b'X';
    assert_eq!(
        FrozenAtomBase::from_bytes(&bad_magic),
        Err(FrozenAtomError::BadMagic)
    );

    let mut bad_boot = base.to_bytes();
    let utf8_len = u32::from_le_bytes(bad_boot[16..20].try_into().unwrap()) as usize;
    let utf8_start = bad_magic.len() - utf8_len;
    bad_boot[utf8_start] = b'Z'; // Corrupts "ok" -> "Zk"
    assert_eq!(
        FrozenAtomBase::from_bytes(&bad_boot),
        Err(FrozenAtomError::BootstrapMismatch { id: 1 })
    );
}

#[test]
fn scan_beam_iff_atoms_handles_otp28_long_form_and_classic_atu8() {
    // Build a synthetic FOR1/BEAM container with an OTP 28+ negative-count varint AtU8 chunk.
    let mut atu8 = Vec::new();
    atu8.extend_from_slice(&(-3i32).to_be_bytes());
    // Entry 1: "my_mod" (len 6 -> 1-byte varint `(6 << 4) = 0x60`)
    atu8.push(6 << 4);
    atu8.extend_from_slice(b"my_mod");
    // Entry 2: "" (len 0 -> `0x00`)
    atu8.push(0);
    // Entry 3: 20-byte atom (len 20 >= 16 -> 2-byte varint `0x08`, `20`)
    let long_name = "twenty_char_atom_xyz";
    assert_eq!(long_name.len(), 20);
    atu8.push(0x08);
    atu8.push(20);
    atu8.extend_from_slice(long_name.as_bytes());

    let beam = beam_with_atom_chunk(b"AtU8", &atu8);
    let mut scanned = Vec::new();
    scan_beam_iff_atoms(&beam, &mut scanned).expect("valid OTP 28+ AtU8 chunk");
    assert_eq!(scanned, vec!["my_mod", "", long_name]);
}

fn beam_with_atom_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let pad = (4 - (data.len() % 4)) % 4;
    let form_size = (4 + 8 + data.len() + pad) as u32;
    let mut beam = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&form_size.to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(tag);
    beam.extend_from_slice(&(data.len() as u32).to_be_bytes());
    beam.extend_from_slice(data);
    beam.resize(beam.len() + pad, 0);
    beam
}

#[test]
fn frozen_constructors_enforce_the_canonical_atom_character_limit() {
    let limit = "é".repeat(255);
    let too_long = "é".repeat(256);
    assert!(erly_symbols::Atom::from_utf8(too_long.as_bytes()).is_err());
    assert!(FrozenAtomBase::from_atoms([&limit]).is_ok());
    assert!(FrozenAtomBase::from_atoms([&too_long]).is_err());
    let ordered = |tail| BOOTSTRAP_ATOMS.into_iter().chain([tail]);
    assert!(FrozenAtomBase::from_ordered_atoms(ordered(&limit)).is_ok());
    assert!(FrozenAtomBase::from_ordered_atoms(ordered(&too_long)).is_err());
}

#[test]
fn sealed_frozen_bases_keep_order_and_reject_duplicate_names() {
    let names = BOOTSTRAP_ATOMS.into_iter().chain(["z_first", "a_second"]);
    let base = FrozenAtomBase::from_ordered_atoms(names).unwrap();
    assert_eq!(base.lookup("z_first"), Some(49));
    assert_eq!(base.lookup("a_second"), Some(50));
    assert_eq!(FrozenAtomBase::from_bytes(base.as_bytes()).unwrap(), base);

    for pair in [["ok", "unique"], ["same", "same"]] {
        let result = FrozenAtomBase::from_ordered_atoms(BOOTSTRAP_ATOMS.into_iter().chain(pair));
        assert!(matches!(result, Err(FrozenAtomError::InvalidTail { .. })));
    }
}

#[test]
fn frozen_decoder_rejects_an_oversize_name_in_an_intact_index() {
    let base = FrozenAtomBase::from_atoms(["é".repeat(128)]).unwrap();
    let mut bytes = base.to_bytes();
    let index_start = 24 + (base.len() + 1) * 4;
    let names_start = bytes.len() - base.utf8_byte_len();
    let id = (base.len() as u32).to_le_bytes();
    let (index, _) = bytes[index_start..names_start].as_chunks_mut::<8>();
    let old = index.iter_mut().find(|bucket| bucket[4..] == id).unwrap();
    // The tail name was inserted last, so removing it preserves every other probe chain.
    old.fill(0);
    let name = [b'z'; 256];
    let hash = dreamvm_core_word::hash_atom_bytes(&name);
    let mask = index.len() - 1;
    let mut slot = hash as usize & mask;
    while index[slot][4..] != [0; 4] {
        slot = (slot + 1) & mask;
    }
    index[slot][..4].copy_from_slice(&hash.to_le_bytes());
    index[slot][4..].copy_from_slice(&id);
    let tail = bytes.len() - name.len();
    bytes[tail..].copy_from_slice(&name);
    assert!(FrozenAtomBase::from_bytes(&bytes).is_err());
}

#[test]
fn frozen_decoder_distinguishes_corrupt_buckets_from_index_wide_errors() {
    let base = FrozenAtomBase::bootstrap();
    let mut bytes = base.to_bytes();
    let index_start = 24 + (base.len() + 1) * 4;
    let names_start = bytes.len() - base.utf8_byte_len();
    let slot = bytes[index_start..names_start]
        .as_chunks::<8>()
        .0
        .iter()
        .position(|bucket| bucket[4..] != [0; 4])
        .unwrap();
    let start = index_start + slot * 8;
    bytes[start + 4..start + 8].fill(0xff);
    let corrupt_bucket = FrozenAtomBase::from_bytes(&bytes).unwrap_err();
    assert_eq!(
        corrupt_bucket.to_string(),
        format!("frozen atom hash bucket {slot} is corrupt")
    );
    bytes[start..start + 8].fill(0);
    let inconsistent_index = FrozenAtomBase::from_bytes(&bytes).unwrap_err();
    assert_eq!(
        inconsistent_index.to_string(),
        "frozen atom hash index is inconsistent"
    );
}

#[test]
fn atom_scanning_rejects_an_oversize_utf8_name() {
    for count in [255, 256] {
        let name = "é".repeat(count);
        let len = name.len();
        let mut atu8 = (-1i32).to_be_bytes().to_vec();
        atu8.extend_from_slice(&[0x08 | ((len >> 8) as u8) << 5, len as u8]);
        atu8.extend_from_slice(name.as_bytes());
        let mut scanned = Vec::new();
        let result = scan_beam_iff_atoms(&beam_with_atom_chunk(b"AtU8", &atu8), &mut scanned);
        if count == 255 {
            result.unwrap();
            assert_eq!(scanned, [name]);
        } else {
            assert!(result.is_err());
            assert!(scanned.is_empty());
        }
    }
}

#[test]
fn malformed_atom_chunks_leave_existing_scan_results_intact() {
    for tag in [b"AtU8", b"Atom"] {
        let mut data = 2u32.to_be_bytes().to_vec();
        data.extend_from_slice(&[1, b'a', 2, b'b']);
        let mut scanned = vec!["existing".to_owned()];
        assert!(scan_beam_iff_atoms(&beam_with_atom_chunk(tag, &data), &mut scanned).is_err());
        assert_eq!(scanned, ["existing"]);
    }
}
