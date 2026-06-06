//! Differential oracle test for `dreamvm-atom-table` (ADR 0008).
//!
//! Loads the committed oracle from `tests/oracles/atom_table_oracle.toml`,
//! which captures OTP 29.0.1-verified behaviour for a known atom input
//! sequence, then verifies DREAM's `AtomTable` produces matching `ord0`
//! collation keys.
//!
//! # Differential surface
//!
//! The observable behaviour anchored here is the `ord0` field: the first-4-
//! byte staggered-shift collation key computed in OTP atom.c:173-184:
//!
//!   `(c[0] << 23) + (c[1] << 15) + (c[2] << 7) + (c[3] >> 1)`
//!
//! This key determines atom sort order at the BEAM level. An incorrect
//! formula would silently produce wrong ordering for OTP maps, ets ordered
//! sets, and any code path that walks atoms by ord0-then-memcmp. The
//! oracle pins the values against OTP so a drift cannot go undetected.
//!
//! # Why not raw atom IDs?
//!
//! OTP assigns atom IDs globally at boot; they accumulate from hundreds of
//! pre-interned system atoms before user code runs. DREAM's IDs are fresh
//! per `AtomTable::new()`. Raw IDs cannot be compared across implementations.
//! `ord0` is stable: it depends only on the atom name's UTF-8 bytes.
//!
//! # Additional invariants verified
//!
//! - Duplicate intern of the same name returns an `AtomIndex` that compares
//!   equal to the first (AtomIndex equality is on the canonical `Atom`).
//! - The 255-character atom interns successfully; ord0 matches OTP.
//! - The 256-character atom is rejected with `NameTooLong`.
//! - Unicode atoms (U+00E9 e-acute, U+4E2D zhong) intern and round-trip.
//! - Latin-1 0xE9 interns to the same `AtomIndex` as UTF-8 U+00E9.

#![allow(missing_docs)]

use dreamvm_atom_table::{AtomTable, AtomTableError};

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

/// Top-level oracle file structure.
#[derive(Debug, serde::Deserialize)]
struct OracleFile {
    provenance: Provenance,
    entries: Vec<OracleEntry>,
}

/// Provenance metadata -- logged on assertion failure for traceability.
#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    generated_at: String,
}

/// One oracle entry: an atom name + the OTP-verified `ord0` value.
#[derive(Debug, serde::Deserialize)]
struct OracleEntry {
    /// Human-readable identifier.
    name: String,
    /// The atom name as a UTF-8 string.
    ///
    /// Mutually exclusive with `atom_byte_repeat`. Exactly one must be
    /// present per entry.
    #[serde(default)]
    atom: Option<String>,
    /// Compact representation for long repeated-byte atoms (e.g. 255 x 'a').
    ///
    /// Generates the atom name by repeating `byte` exactly `count` times.
    /// Used for the max-length (255-char) edge case to avoid embedding 255
    /// literal 'a' characters in the TOML.
    #[serde(default)]
    atom_byte_repeat: Option<ByteRepeat>,
    /// The OTP-verified `ord0` collation key for this atom.
    ord0: u32,
    /// If present, names a prior entry whose atom is the same; the
    /// `AtomIndex` for this entry must equal the one from `duplicate_of`.
    #[serde(default)]
    duplicate_of: Option<String>,
    /// Whether this is the max-length atom (255 chars). When true, the test
    /// also verifies that a 256-character version is rejected.
    #[serde(default)]
    is_max_length: bool,
}

/// Compact repeated-byte atom spec used for long atoms.
#[derive(Debug, serde::Deserialize)]
struct ByteRepeat {
    byte: u8,
    count: usize,
}

impl OracleEntry {
    /// Decode the atom name from either `atom` or `atom_byte_repeat`.
    ///
    /// Panics if neither is set (test-author error, not a recoverable
    /// condition -- the oracle file is malformed).
    fn atom_name(&self) -> String {
        match (&self.atom, &self.atom_byte_repeat) {
            (Some(s), None) => s.clone(),
            (None, Some(rep)) => {
                // Repeated single bytes: all ASCII or Latin-1; safe as UTF-8
                // because byte <= 127 for ASCII atoms (and the 255-'a' case).
                String::from_utf8(vec![rep.byte; rep.count])
                    .expect("atom_byte_repeat must produce valid UTF-8")
            }
            (Some(_), Some(_)) => panic!(
                "oracle entry {:?}: both `atom` and `atom_byte_repeat` are set; \
                 exactly one must be present",
                self.name
            ),
            (None, None) => panic!(
                "oracle entry {:?}: neither `atom` nor `atom_byte_repeat` is set; \
                 exactly one must be present",
                self.name
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Oracle load helper
// ---------------------------------------------------------------------------

fn load_oracle() -> OracleFile {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("oracles")
        .join("atom_table_oracle.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read oracle {path:?}: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse oracle {path:?}: {e}"))
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Atom-table differential oracle.
///
/// Verifies that DREAM's `AtomTable` produces ord0 values matching the OTP-
/// captured oracle for the canonical test atom sequence. Also validates all
/// the secondary invariants documented in the module header.
///
/// Citing ADR 0008: all crates whose behaviour must match C BEAM require a
/// differential oracle. The atom-table's `ord0` is BEAM's sort key for atoms;
/// divergence here would corrupt atom ordering silently.
#[test]
fn atom_table_differential_oracle() {
    let oracle = load_oracle();
    let table = AtomTable::default();

    // Keep a name-to-AtomIndex map to verify duplicate-of invariants.
    let mut interned: std::collections::HashMap<String, dreamvm_term::AtomIndex> =
        std::collections::HashMap::new();

    eprintln!(
        "atom-table oracle: otp_version={} generated_at={}",
        oracle.provenance.otp_version, oracle.provenance.generated_at
    );

    for entry in &oracle.entries {
        let atom_name = entry.atom_name();

        // Intern the atom.
        let idx = table
            .intern(&atom_name)
            .unwrap_or_else(|e| panic!("oracle entry {:?}: intern failed: {e}", entry.name));

        // Verify ord0 matches OTP.
        let got_ord0 = table
            .ord0(idx.clone())
            .unwrap_or_else(|| panic!("oracle entry {:?}: ord0 returned None", entry.name));
        assert_eq!(
            got_ord0, entry.ord0,
            "oracle entry {:?}: ord0 mismatch for atom {:?}: \
             DREAM produced {got_ord0}, OTP oracle says {}",
            entry.name, atom_name, entry.ord0
        );

        // Verify round-trip: by_index returns the original name.
        let retrieved = table
            .by_index(idx.clone())
            .unwrap_or_else(|| panic!("oracle entry {:?}: by_index returned None", entry.name));
        assert_eq!(
            retrieved.as_ref(),
            atom_name.as_str(),
            "oracle entry {:?}: by_index name mismatch: expected {:?}, got {:?}",
            entry.name,
            atom_name,
            retrieved.as_ref()
        );

        // Verify by_name lookup agrees.
        let by_name_idx = table.by_name(&atom_name).unwrap_or_else(|| {
            panic!(
                "oracle entry {:?}: by_name returned None after intern",
                entry.name
            )
        });
        assert_eq!(
            idx, by_name_idx,
            "oracle entry {:?}: by_name index differs from intern index",
            entry.name
        );

        // Duplicate-of check: same name must return equal AtomIndex.
        if let Some(ref canonical_name) = entry.duplicate_of {
            let canonical_idx = interned.get(canonical_name.as_str()).unwrap_or_else(|| {
                panic!(
                    "oracle entry {:?}: duplicate_of {:?} not yet interned; \
                         oracle entries must be ordered so the canonical comes first",
                    entry.name, canonical_name
                )
            });
            assert_eq!(
                &idx, canonical_idx,
                "oracle entry {:?}: duplicate intern of {:?} must return the \
                 same AtomIndex as the canonical {:?}",
                entry.name, atom_name, canonical_name
            );
        }

        // Max-length guard: also verify the 256-char version is rejected.
        if entry.is_max_length {
            // Construct a 256-char atom by appending one 'a' to the 255-char name.
            let too_long_256 = format!("{atom_name}a");
            assert_eq!(too_long_256.len(), 256);
            let result = table.intern(&too_long_256);
            assert!(
                matches!(
                    result,
                    Err(AtomTableError::NameTooLong { len: 256, max: 255 })
                ),
                "oracle entry {:?}: expected NameTooLong(256,255) for 256-char atom, \
                 got {result:?}",
                entry.name
            );
        }

        // Track for duplicate-of lookups. Store under the entry name (which is
        // unique across the file); also under the atom name so duplicate entries
        // can find the canonical AtomIndex by atom name if needed.
        interned
            .entry(entry.name.clone())
            .or_insert_with(|| idx.clone());
        interned
            .entry(atom_name.clone())
            .or_insert_with(|| idx.clone());
    }
}

// ---------------------------------------------------------------------------
// Latin-1 <-> UTF-8 canonical form (not in the TOML, verified as a companion
// invariant)
// ---------------------------------------------------------------------------

/// Latin-1 0xE9 and UTF-8 U+00E9 must intern to the same AtomIndex and
/// produce the same ord0. This is the canonical form invariant: OTP treats
/// atom names as UTF-8 internally; Latin-1 bytes are re-encoded to UTF-8
/// before interning (atom.c: erts_atom_put_index with ERTS_ATOM_ENC_LATIN1).
///
/// Verified against OTP 29.0.1.
#[test]
fn latin1_and_utf8_e_acute_produce_same_ord0() {
    let table = AtomTable::default();

    // UTF-8 path: intern the U+00E9 codepoint directly.
    let via_utf8 = table.intern("\u{00e9}").expect("U+00E9 must intern");
    let ord0_utf8 = table.ord0(via_utf8.clone()).expect("ord0 must be Some");

    // Latin-1 path: intern the 0xE9 byte via intern_latin1.
    let via_latin1 = table
        .intern_latin1(&[0xe9u8])
        .expect("latin-1 0xE9 must intern");
    let ord0_latin1 = table.ord0(via_latin1.clone()).expect("ord0 must be Some");

    // Both paths must yield the same AtomIndex (same canonical slot).
    assert_eq!(
        via_utf8, via_latin1,
        "latin-1 0xE9 and UTF-8 U+00E9 must map to the same AtomIndex"
    );

    // And the same ord0 (trivially follows from same slot, but pin explicitly).
    assert_eq!(
        ord0_utf8, ord0_latin1,
        "latin-1 0xE9 and UTF-8 U+00E9 must have the same ord0"
    );

    // The oracle value for e-acute is 1641316352 (UTF-8 bytes 0xC3, 0xA9).
    assert_eq!(
        ord0_utf8, 1641316352,
        "e-acute ord0 must match OTP oracle value 1641316352"
    );
}

// ---------------------------------------------------------------------------
// Uniqueness: distinct names in the oracle must have distinct AtomIndex values
// ---------------------------------------------------------------------------

/// Every distinct atom name in the oracle must receive a distinct AtomIndex.
///
/// This re-runs all oracle interns into a fresh table and checks that no two
/// distinct names share a packed index. This is an invariant test that does
/// not require OTP comparison; it verifies DREAM's collision-freeness.
#[test]
fn distinct_oracle_atoms_receive_distinct_indices() {
    let oracle = load_oracle();
    let table = AtomTable::default();

    // Collect (name, index) for all *distinct* atom names.
    let mut seen: std::collections::HashMap<String, dreamvm_term::AtomIndex> =
        std::collections::HashMap::new();

    for entry in &oracle.entries {
        let name = entry.atom_name();
        let idx = table.intern(&name).unwrap_or_else(|e| {
            panic!(
                "oracle entry {:?}: intern failed in uniqueness check: {e}",
                entry.name
            )
        });
        // If this name was already inserted (duplicate entry), the stored index
        // must equal the one we just got; we do not insert a second entry.
        seen.entry(name).or_insert(idx);
    }

    // All stored indices must be distinct.
    let mut index_values: Vec<u32> = seen.values().map(|i| i.index()).collect();
    index_values.sort_unstable();
    let before_dedup = index_values.len();
    index_values.dedup();
    assert_eq!(
        before_dedup,
        index_values.len(),
        "distinct atom names must receive distinct packed indices; \
         found a collision in the oracle atom set"
    );
}
