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

    // Round-trip binary serialization: `from_bytes` copies and `from_static_bytes`
    // borrows in place, sharing one validation and layout.
    let encoded = base.to_bytes();
    assert_eq!(&encoded[0..8], &FROZEN_ATOMS_MAGIC);
    let decoded = Arc::new(FrozenAtomBase::from_bytes(&encoded).expect("round-trip valid"));
    let static_encoded: &'static [u8] = Box::leak(encoded.clone().into_boxed_slice());
    assert_eq!(
        FrozenAtomBase::from_static_bytes(static_encoded).expect("static round-trip valid"),
        *decoded
    );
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

    // A frozen-only table serves `with_read_slice` from the shared dense view;
    // the reentrant lookup below resolves before any dynamic lock is taken.
    table.with_read_slice(|slice| {
        assert_eq!(slice.len(), 55);
        assert_eq!(slice[0], "");
        assert_eq!(slice[1], "ok");
        assert_eq!(slice[49], "");
        assert_eq!(slice[50], "alpha");
        assert_eq!(slice[54], "λ_utf8");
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
fn frozen_base_enforces_the_atom_limit_when_full() {
    let extra: Vec<String> = (0..200).map(|i| format!("frozen_mod_{i:04}")).collect();
    let base = Arc::new(FrozenAtomBase::from_atoms(&extra).unwrap());
    assert_eq!(base.len(), 248);

    let limit = AtomLimit::from_request(8_192).unwrap();
    let table = AtomTable::with_frozen_base_and_limit(Arc::clone(&base), limit);
    assert_eq!(table.count(), 248);
    // Exactly `capacity - 248` admissions fit; the loop bound is the declared
    // capacity, not an observed count.
    let fill_0 = table.try_intern("dyn_0").unwrap();
    for n in 1..(8_192 - 248) {
        assert_eq!(
            table.try_intern(&format!("dyn_{n}")).unwrap() as usize,
            249 + n
        );
    }
    assert_eq!(table.count(), 8_192);
    assert_eq!(
        table.try_intern("overflow_atom"),
        Err(AtomTableFull { limit: 8_192 })
    );
    // Existing frozen and dynamic atoms still succeed when full.
    assert_eq!(
        table.try_intern("frozen_mod_0042"),
        Ok(base.lookup("frozen_mod_0042").unwrap())
    );
    assert_eq!(table.try_intern("dyn_0"), Ok(fill_0));
}

#[test]
fn frozen_base_clamps_smaller_atom_limit_so_count_never_exceeds_limit() {
    let extra: Vec<String> = (0..200).map(|i| format!("clamp_mod_{i:04}")).collect();
    let base = Arc::new(FrozenAtomBase::from_atoms(&extra).unwrap());
    assert_eq!(base.len(), 248);

    let tiny_limit = AtomLimit::from_exact_cap(16);
    let table = AtomTable::with_frozen_base_and_limit(Arc::clone(&base), tiny_limit);
    assert_eq!(table.count(), 248);
    assert_eq!(table.limit().capacity(), 248);
    assert!(table.count() as u64 <= table.limit().capacity());
    // Frozen atoms remain resolvable, while any new dynamic atom is refused cleanly.
    assert_eq!(
        table.try_intern("clamp_mod_0007"),
        Ok(base.lookup("clamp_mod_0007").unwrap())
    );
    assert_eq!(
        table.try_intern("brand_new_atom"),
        Err(AtomTableFull { limit: 248 })
    );
}

#[test]
fn frozen_base_rejects_corrupt_blobs_with_typed_errors() {
    let base = FrozenAtomBase::bootstrap();
    let utf8_len = u32::from_le_bytes(base.as_bytes()[16..20].try_into().unwrap()) as usize;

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

    // Header flags outside the defined set are refused before any decode.
    let mut bad_flags = base.to_bytes();
    bad_flags[20..24].copy_from_slice(&2u32.to_le_bytes());
    assert_eq!(
        FrozenAtomBase::from_bytes(&bad_flags),
        Err(FrozenAtomError::UnsupportedHeaderFlags)
    );

    // An offset leaving the UTF-8 section is refused.
    let mut bad_offset = base.to_bytes();
    bad_offset[24 + 4..24 + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        FrozenAtomBase::from_bytes(&bad_offset),
        Err(FrozenAtomError::InvalidOffsets)
    );

    // A name section that is not UTF-8 is refused.
    let mut bad_utf8 = base.to_bytes();
    let utf8_start = bad_utf8.len() - utf8_len;
    bad_utf8[utf8_start] = 0xFF;
    assert_eq!(
        FrozenAtomBase::from_bytes(&bad_utf8),
        Err(FrozenAtomError::InvalidName)
    );

    // A flipped bootstrap name is refused by the canonical ID check.
    let mut bad_boot = base.to_bytes();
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

    // The same names through a classic positive-count AtU8 chunk.
    let mut classic = 3u32.to_be_bytes().to_vec();
    classic.extend_from_slice(&[6]);
    classic.extend_from_slice(b"my_mod");
    classic.push(0);
    classic.push(20);
    classic.extend_from_slice(long_name.as_bytes());
    let mut scanned = Vec::new();
    scan_beam_iff_atoms(&beam_with_atom_chunk(b"AtU8", &classic), &mut scanned)
        .expect("valid classic AtU8 chunk");
    assert_eq!(scanned, vec!["my_mod", "", long_name]);
}

#[test]
fn frozen_decoder_rejects_a_bucket_displaced_off_its_probe_chain() {
    let base = FrozenAtomBase::bootstrap();
    let mut bytes = base.to_bytes();
    let index_start = 24 + (base.len() + 1) * 4;
    let names_start = bytes.len() - base.utf8_byte_len();
    let mask = (names_start - index_start) / 8 - 1;
    let target = "control";
    let hash = dreamvm_core_word::hash_atom_bytes(target.as_bytes());
    let id_bytes = (base.len() as u32).to_le_bytes();

    // Remove the bucket that holds "control" (the last bootstrap id).
    let mut home = hash as usize & mask;
    while bytes[index_start + home * 8 + 4..index_start + home * 8 + 8] != id_bytes {
        home = (home + 1) & mask;
    }
    bytes[index_start + home * 8..index_start + home * 8 + 8].fill(0);

    // Mark the probe path its lookup walks, so the reinserted bucket lands
    // where the walk can never reach it.
    let mut on_chain = vec![false; mask + 1];
    let mut walk = hash as usize & mask;
    while bytes[index_start + walk * 8 + 4..index_start + walk * 8 + 8] != [0; 4] {
        on_chain[walk] = true;
        walk = (walk + 1) & mask;
    }
    on_chain[home] = true;
    let slot = (0..=mask)
        .find(|&s| {
            !on_chain[s] && bytes[index_start + s * 8 + 4..index_start + s * 8 + 8] == [0; 4]
        })
        .expect("a 128-slot table with 48 entries has free slots off the chain");
    bytes[index_start + slot * 8..index_start + slot * 8 + 4].copy_from_slice(&hash.to_le_bytes());
    bytes[index_start + slot * 8 + 4..index_start + slot * 8 + 8].copy_from_slice(&id_bytes);

    // The stored entry stays internally consistent but is unreachable.
    assert_eq!(
        FrozenAtomBase::from_bytes(&bytes),
        Err(FrozenAtomError::CorruptBucket { slot: None })
    );
}

#[test]
fn scan_prefers_the_final_atu8_chunk_and_the_legacy_atom_fallback() {
    // Legacy `Atom` alone decodes Latin-1 bytes as Unicode scalar values.
    let mut legacy = 2u32.to_be_bytes().to_vec();
    legacy.extend_from_slice(&[3, b'e', b'r', b'l', 1, 0xFF]);
    let mut scanned = Vec::new();
    scan_beam_iff_atoms(&beam_with_atom_chunk(b"Atom", &legacy), &mut scanned)
        .expect("valid legacy Atom chunk");
    assert_eq!(scanned, ["erl".to_owned(), '\u{FF}'.to_string()]);

    // Modern `AtU8` supersedes `Atom` wherever it appears, and the final
    // `AtU8` occurrence wins over an earlier one.
    let mut first = 1u32.to_be_bytes().to_vec();
    first.extend_from_slice(&[1, b'a']);
    let mut second = 1u32.to_be_bytes().to_vec();
    second.extend_from_slice(&[1, b'b']);
    let beam = beam_with_chunks(&[(b"AtU8", &first), (b"Atom", &legacy), (b"AtU8", &second)]);
    let mut scanned = Vec::new();
    scan_beam_iff_atoms(&beam, &mut scanned).expect("mixed chunks with AtU8 precedence");
    assert_eq!(scanned, ["b".to_owned()]);
}

fn beam_with_atom_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    beam_with_chunks(&[(tag, data)])
}

fn beam_with_chunks(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let body: usize = chunks
        .iter()
        .map(|(_, data)| 8 + data.len() + (4 - data.len() % 4) % 4)
        .sum();
    let mut beam = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&((4 + body) as u32).to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    for &(tag, data) in chunks.iter() {
        let pad = (4 - data.len() % 4) % 4;
        beam.extend_from_slice(tag);
        beam.extend_from_slice(&(data.len() as u32).to_be_bytes());
        beam.extend_from_slice(data);
        beam.resize(beam.len() + pad, 0);
    }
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
