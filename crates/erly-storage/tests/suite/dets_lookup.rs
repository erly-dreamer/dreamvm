//! By-key `DetsFile::lookup` over the committed OTP-produced
//! fixtures. Covers a hit, a miss, and multi-hit bag /
//! duplicate_bag keys. Structural exact-equality filtering is
//! witnessed by the collision tests, where two distinct keys share a
//! slot and lookup must return only the queried key's object.

use erly_etf::{Term, portable_hash};
use erly_storage::dets::{DetsError, DetsFile, HashMethod, parse, parse_permissive};
use erly_symbols::Atom;
use std::fs;
use std::path::PathBuf;

const HEADEND: usize = 312;
const SLOTS_PER_SEGMENT: u32 = 256;
const SEGS_PER_PART: u32 = 512;
const LEGACY_DETS_PHASH_RANGE: u64 = 0x03ff_ffff;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dets")
        .join(name)
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("four-byte DETS word"),
    )
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn slot_pointer_offset(bytes: &[u8], slot: u32) -> usize {
    let segment = slot / SLOTS_PER_SEGMENT;
    let part = segment / SEGS_PER_PART;
    let part_base = read_u32(bytes, HEADEND + 4 * part as usize) as usize;
    let segment_base = read_u32(bytes, part_base + 4 * (segment % SEGS_PER_PART) as usize) as usize;
    segment_base + 8 * (slot % SLOTS_PER_SEGMENT) as usize + 4
}

fn target_slot(file: &DetsFile<'_>, key: &Term) -> u32 {
    // Mirrors the production slot arithmetic (`dets/file.rs::lookup_slot`)
    // so tests can target the collection a key lands in. This helper is
    // a test-local address calculator, not a check of the formula: the
    // formula itself is witnessed independently by the OTP-produced
    // oracle fixtures, whose hits and misses were placed by real OTP
    // hashing.
    let header = file.header();
    let hash = match header.hash_method {
        HashMethod::Phash2 => u64::from(portable_hash::phash2(key).expect("portable phash2 key")),
        HashMethod::Phash => {
            portable_hash::phash_range(key, LEGACY_DETS_PHASH_RANGE)
                .expect("portable legacy phash key")
                .expect("valid DETS phash range")
                - 1
        }
    };
    let base = match header.hash_method {
        HashMethod::Phash2 => (hash as u32) & (header.m - 1),
        HashMethod::Phash => (hash % u64::from(header.m)) as u32,
    };
    if base < header.n {
        match header.hash_method {
            HashMethod::Phash2 => (hash as u32) & (2 * header.m - 1),
            HashMethod::Phash => (hash % u64::from(2 * header.m)) as u32,
        }
    } else {
        base
    }
}

fn key_with_marker(file: &DetsFile<'_>, marker: &str) -> Term {
    file.objects()
        .map(Result::unwrap)
        .find_map(|object| match object.object() {
            Term::Tuple(elements) if elements.get(1) == Some(&atom(marker)) => {
                Some(object.key().clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("fixture contains marker {marker}"))
}

fn indexed_fixture(name: &str) -> Vec<u8> {
    fs::read(fixture_path(name)).expect("read fixture")
}

/// set-typical.dets has keypos 1 and integer / atom / binary /
/// tuple keys. A hit returns exactly the one matching object.
#[test]
fn set_lookup_hits_single_object() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&Term::SmallInteger(5)).expect("lookup");
    assert_eq!(hits.len(), 1, "set key holds at most one object");
    assert_eq!(hits[0].key(), &Term::SmallInteger(5));
    assert_eq!(
        hits[0].object(),
        &Term::Tuple(vec![
            Term::SmallInteger(5),
            atom("epsilon"),
            Term::Integer(12345),
        ])
    );
}

/// A compound (tuple) key resolves under structural equality.
#[test]
fn set_lookup_compound_key() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let key = Term::Tuple(vec![atom("compound"), atom("key")]);
    let hits = dets.lookup(&key).expect("lookup");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key(), &key);
}

/// A key that is not present returns an empty vector, not an error.
#[test]
fn set_lookup_miss_is_empty() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&Term::Integer(9999)).expect("lookup");
    assert!(hits.is_empty(), "absent key yields empty result");
}

/// A float 5.0, absent from the table, returns an empty result like
/// any other missing key. The integer key 5 lives in a different
/// collection, so this witnesses the miss contract rather than
/// same-slot equality filtering; the collision tests below cover
/// filtering of distinct keys that do share a slot.
#[test]
fn set_lookup_float_lookalike_miss_is_empty() {
    use erly_etf::EtfFloat;
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let five_point_zero = EtfFloat::try_from(5.0).expect("finite float");
    let hits = dets.lookup(&Term::Float(five_point_zero)).expect("lookup");
    assert!(hits.is_empty(), "absent float key yields empty result");
}

/// bag-typical.dets: key `one` holds three distinct objects; lookup
/// returns all of them in slot order.
#[test]
fn bag_lookup_returns_all_objects_for_key() {
    let bytes = fs::read(fixture_path("bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("one")).expect("lookup");
    let values: Vec<Term> = hits
        .iter()
        .map(|o| match o.object() {
            Term::Tuple(elems) => elems[1].clone(),
            other => panic!("expected tuple object, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![atom("alpha"), atom("beta"), atom("gamma")],
        "bag key `one` returns its three objects in slot order"
    );

    // Every returned object carries the queried key.
    for hit in &hits {
        assert_eq!(hit.key(), &atom("one"));
    }
}

/// A bag key holding a single object returns exactly one.
#[test]
fn bag_lookup_single_object_key() {
    let bytes = fs::read(fixture_path("bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("three")).expect("lookup");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].object(),
        &Term::Tuple(vec![atom("three"), atom("only")])
    );
}

/// duplicate_bag keeps duplicate objects; lookup returns them all,
/// duplicates included, in iteration order. The fixture's three copies
/// are structurally identical, so this test witnesses multiplicity --
/// reordering the results cannot change the predicate. Ordering with
/// distinguishable entries is covered by the bag test above.
#[test]
fn duplicate_bag_lookup_keeps_duplicates() {
    let bytes = fs::read(fixture_path("duplicate-bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("key3")).expect("lookup");
    assert_eq!(hits.len(), 3, "duplicate_bag retains all three dupes");
    for hit in &hits {
        assert_eq!(hit.object(), &Term::Tuple(vec![atom("key3"), atom("dupe")]));
    }
}

/// duplicate_bag miss is empty.
#[test]
fn duplicate_bag_lookup_miss_is_empty() {
    let bytes = fs::read(fixture_path("duplicate-bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("absent")).expect("lookup");
    assert!(hits.is_empty());
}

/// Both OTP hash methods select the same collection for a deliberate
/// collision, then exact equality discards the other key.
#[test]
fn indexed_lookup_filters_same_slot_collisions() {
    for fixture in ["set-indexed-phash2.dets", "set-indexed-phash.dets"] {
        let bytes = indexed_fixture(fixture);
        let dets = parse(&bytes).expect("parse fixture");
        let key_a = key_with_marker(&dets, "collision_a");
        let key_b = key_with_marker(&dets, "collision_b");

        assert_ne!(key_a, key_b);
        assert_eq!(target_slot(&dets, &key_a), target_slot(&dets, &key_b));
        for (key, marker) in [(key_a, "collision_a"), (key_b, "collision_b")] {
            let hits = dets.lookup(&key).expect("indexed collision lookup");
            assert_eq!(hits.len(), 1, "{fixture}: collision must be filtered");
            assert_eq!(
                hits[0].object(),
                &Term::Tuple(vec![key, atom(marker)]),
                "{fixture}: exact key selects its own object"
            );
        }
    }
}

/// Compound keys and all portable identity terms in the OTP-written fixtures
/// use indexed lookup under both current and legacy hashes.
#[test]
fn indexed_lookup_supports_compound_and_identity_keys() {
    for fixture in ["set-indexed-phash2.dets", "set-indexed-phash.dets"] {
        let bytes = indexed_fixture(fixture);
        let dets = parse(&bytes).expect("parse fixture");
        for marker in [
            "compound_value",
            "pid_value",
            "port_value",
            "reference_value",
        ] {
            let key = key_with_marker(&dets, marker);
            let hits = dets.lookup(&key).expect("indexed lookup");
            assert_eq!(hits.len(), 1, "{fixture}: {marker}");
            assert_eq!(hits[0].key(), &key, "{fixture}: {marker}");
            // The returned object is exactly the object full iteration
            // yields for that key: lookup returns whole stored
            // objects, not key-only projections.
            let expected = dets
                .objects()
                .map(Result::unwrap)
                .find(|object| object.key() == &key)
                .expect("{fixture}: object present in full iteration")
                .into_object();
            assert_eq!(hits[0].object(), &expected, "{fixture}: {marker}");
        }
        assert!(
            dets.lookup(&atom("absent"))
                .expect("indexed miss")
                .is_empty(),
            "{fixture}: absent portable key"
        );
    }
}

/// ETF carries a native-record value but not enough VM-local field-order
/// metadata to reproduce OTP hashing. Lookup therefore falls back to the
/// exact scan and still finds the OTP-persisted object.
#[test]
fn indexed_lookup_falls_back_for_native_records() {
    for fixture in ["set-indexed-phash2.dets", "set-indexed-phash.dets"] {
        let bytes = indexed_fixture(fixture);
        let dets = parse(&bytes).expect("parse fixture");
        let key = key_with_marker(&dets, "native_record_value");
        let hash_error = match dets.header().hash_method {
            HashMethod::Phash2 => portable_hash::phash2(&key).unwrap_err(),
            HashMethod::Phash => {
                portable_hash::phash_range(&key, LEGACY_DETS_PHASH_RANGE).unwrap_err()
            }
        };
        assert_eq!(
            hash_error,
            portable_hash::HashError::NonPortableNativeRecordOrder { field_count: 3 },
            "{fixture}: native record must take the documented fallback"
        );

        let hits = dets.lookup(&key).expect("exact native-record fallback");
        assert_eq!(hits.len(), 1, "{fixture}");
        assert_eq!(hits[0].key(), &key, "{fixture}");
        // The stored object is the `{key, marker}` tuple the fixture
        // persists; asserting it directly keeps the fallback witness
        // independent of the scan it exercises.
        assert_eq!(
            hits[0].object(),
            &Term::Tuple(vec![key.clone(), atom("native_record_value")]),
            "{fixture}: fallback returns the stored object"
        );
    }
}

/// OTP linear hashing grows incrementally. A key in a split slot at or beyond
/// the base modulus proves lookup uses `n` and `next`, not just `hash rem m`.
#[test]
fn indexed_lookup_reaches_grown_split_slots() {
    let bytes = fs::read(fixture_path("set-grown.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");
    assert!(dets.header().next > dets.header().m);
    let key = dets
        .objects()
        .map(Result::unwrap)
        .map(|object| object.key().clone())
        .find(|key| target_slot(&dets, key) >= dets.header().m)
        .expect("grown fixture has an object in a split slot");
    let hits = dets.lookup(&key).expect("lookup split slot");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key(), &key);
}

/// Point lookup consults only its target collection: unrelated corruption is
/// invisible, while the same corruption in the selected slot stays typed.
#[test]
fn indexed_lookup_localizes_slot_corruption() {
    let bytes = indexed_fixture("set-indexed-phash2.dets");
    let dets = parse(&bytes).expect("parse fixture");
    let key = key_with_marker(&dets, "compound_value");
    let target = target_slot(&dets, &key);
    let unrelated = (0..dets.header().next)
        .find(|slot| *slot != target && read_u32(&bytes, slot_pointer_offset(&bytes, *slot)) != 0)
        .expect("fixture has another populated slot");

    let mut unrelated_corrupt = bytes.clone();
    write_u32(
        &mut unrelated_corrupt,
        slot_pointer_offset(&bytes, unrelated),
        u32::MAX,
    );
    let parsed = parse(&unrelated_corrupt).expect("slot pointer is outside header digest");
    let hits = parsed
        .lookup(&key)
        .expect("unrelated slot is not consulted");
    assert_eq!(hits.len(), 1);

    let mut target_corrupt = bytes;
    let target_pointer_offset = slot_pointer_offset(&target_corrupt, target);
    write_u32(&mut target_corrupt, target_pointer_offset, u32::MAX);
    let parsed = parse(&target_corrupt).expect("slot pointer is outside header digest");
    assert!(matches!(
        parsed.lookup(&key),
        Err(DetsError::PointerOutOfRange {
            offset: u32::MAX,
            ..
        })
    ));
}

/// Corrupt linear-hash metadata is rejected before either narrowing or the
/// native-record fallback can produce a misleading answer.
#[test]
fn lookup_rejects_invalid_linear_hash_state() {
    let mut bytes = fs::read(fixture_path("set-indexed-phash2.dets")).expect("read fixture");
    write_u32(&mut bytes, 20, 0); // m
    let dets = parse_permissive(&bytes).expect("permissive bypasses header MD5");
    let portable = atom("absent");
    assert!(matches!(
        dets.lookup(&portable),
        Err(DetsError::InvalidHashState {
            m: 0,
            n: 0,
            next: 256
        })
    ));

    let original = fs::read(fixture_path("set-indexed-phash2.dets")).expect("read fixture");
    let original = parse(&original).expect("parse fixture");
    let native_record = key_with_marker(&original, "native_record_value");
    assert!(matches!(
        dets.lookup(&native_record),
        Err(DetsError::InvalidHashState { m: 0, .. })
    ));

    let mut zero_next = fs::read(fixture_path("set-indexed-phash2.dets")).expect("read fixture");
    write_u32(&mut zero_next, 24, 0); // next
    let dets = parse_permissive(&zero_next).expect("permissive bypasses header MD5");
    assert!(matches!(
        dets.lookup(&portable),
        Err(DetsError::InvalidHashState {
            m: 256,
            n: 0,
            next: 0
        })
    ));

    let mut subsegment_split =
        fs::read(fixture_path("set-indexed-phash2.dets")).expect("read fixture");
    write_u32(&mut subsegment_split, 24, 257); // next
    write_u32(&mut subsegment_split, 52, 1); // n
    let dets = parse_permissive(&subsegment_split).expect("permissive bypasses header MD5");
    assert!(matches!(
        dets.lookup(&portable),
        Err(DetsError::InvalidHashState {
            m: 256,
            n: 1,
            next: 257
        })
    ));
}
