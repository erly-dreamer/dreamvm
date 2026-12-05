//! ADR 0008 differential oracle: assert our structural decoders match
//! beam_lib for each committed fixture. The oracle is hand-maintained
//! alongside its fixtures (see the header of
//! `tests/fixtures/beam_oracle.toml`); this test reads the committed
//! file and cross-checks our decoder output value-for-value.
//!
//! Per ADR 0008 the test asserts on actual values (atom strings, export
//! names + arities, import module + name + arity), not just counts --
//! a count-only oracle cannot catch the class of bugs differential
//! testing exists to surface (wrong UTF-8 slicing, atom-index misread,
//! arity extraction off-by-one).
//!
//! Each entry's `digest_hex` is the hex text of an ETF-encoded map. The
//! decoded sections compared are the atom, export, import and local
//! tables, the `Attr`, `CInf`, `Dbgi`, `LitT` and (when present) `Docs`
//! payloads, the chunk-id set, and the module MD5. Other decoded chunks
//! (`Line`, `Recs`, `DbgB`) appear only in the chunk-id set; `Recs` and
//! `DbgB` also feed the MD5, `Line` does not. Their decoded values are
//! covered by the real-fixture tests.
//!
//! `module_md5` assertion: inside that ETF map, the `module_md5` key holds
//! the `beam_lib:md5/1` digest rendered as hex: a list of 16 two-character
//! charlists. We flatten it back into the 32-character hex string and
//! assert our `ParsedBeam::module_md5()` produces the same 16 bytes.

use erly_beam::{DebugInfo, ParsedBeam};
use erly_etf::Term;

const ORACLE_TOML: &str = include_str!("../fixtures/beam_oracle.toml");

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    path: String,
    digest_hex: String,
}

fn read_fixture(rel_path: &str) -> Vec<u8> {
    // The path is relative to the workspace root.
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let mut full = std::path::PathBuf::from(manifest_dir);
    // Pop "crates/erly-beam" -> workspace root.
    full.pop();
    full.pop();
    full.push(rel_path);
    std::fs::read(&full).unwrap_or_else(|e| panic!("failed to read fixture {rel_path}: {e}"))
}

fn hex_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16).unwrap() as u8;
        let lo = (bytes[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
    }
    out
}

/// Extract a list of elements from a Term, panicking if not a proper list.
fn list_elements(term: &Term, ctx: &str) -> Vec<Term> {
    match term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.clone(),
        Term::Nil => Vec::new(),
        _ => panic!("{ctx}: not a proper list: {term:?}"),
    }
}

/// Pull an integer value out of a Term, accepting both SmallInteger and Integer.
fn as_u32(term: &Term, ctx: &str) -> u32 {
    match term {
        Term::SmallInteger(n) => *n as u32,
        Term::Integer(n) => {
            u32::try_from(*n).unwrap_or_else(|_| panic!("{ctx}: integer {n} out of u32 range"))
        }
        _ => panic!("{ctx}: not an integer: {term:?}"),
    }
}

/// Pull an atom's string out of a Term.
fn as_atom_str(term: &Term, ctx: &str) -> String {
    match term {
        Term::Atom(a) => a.as_str().to_string(),
        _ => panic!("{ctx}: not an atom: {term:?}"),
    }
}

/// Structural Term equality that treats `Term::Map` as a multiset of
/// key-value pairs (Erlang maps have no defined iteration order, but the
/// ETF encoding preserves insertion order, so byte-equal ETF can produce
/// `Term::Map` values whose Vec<(K, V)> ordering differs). Recurses into
/// every composite term so a Map nested inside a Tuple / List / Map value
/// is also compared as a multiset.
fn terms_match_unordered_maps(a: &Term, b: &Term) -> bool {
    match (a, b) {
        (Term::Map(pa), Term::Map(pb)) => {
            if pa.len() != pb.len() {
                return false;
            }
            let mut matched = vec![false; pb.len()];
            for (ka, va) in pa {
                let mut found = false;
                for (i, (kb, vb)) in pb.iter().enumerate() {
                    if matched[i] {
                        continue;
                    }
                    if terms_match_unordered_maps(ka, kb) && terms_match_unordered_maps(va, vb) {
                        matched[i] = true;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return false;
                }
            }
            true
        }
        (Term::Tuple(ta), Term::Tuple(tb)) => {
            ta.len() == tb.len()
                && ta
                    .iter()
                    .zip(tb.iter())
                    .all(|(x, y)| terms_match_unordered_maps(x, y))
        }
        (
            Term::List {
                elements: ea,
                tail: ta,
            },
            Term::List {
                elements: eb,
                tail: tb,
            },
        ) => {
            ea.len() == eb.len()
                && ea
                    .iter()
                    .zip(eb.iter())
                    .all(|(x, y)| terms_match_unordered_maps(x, y))
                && terms_match_unordered_maps(ta, tb)
        }
        _ => a == b,
    }
}

#[test]
fn beam_oracle_matches_our_decoder() {
    let oracle: Oracle = toml::from_str(ORACLE_TOML).expect("oracle.toml parses");
    assert!(!oracle.entry.is_empty(), "oracle should have entries");

    for entry in &oracle.entry {
        let desc = &entry.description;
        let bytes = read_fixture(&entry.path);
        let parsed = ParsedBeam::parse(&bytes).expect("fixture parses");

        let digest_bytes = hex_decode(&entry.digest_hex);
        let digest = erly_etf::decode_with_prefix(&digest_bytes).expect("digest decodes as ETF");

        let map = match &digest {
            Term::Map(pairs) => pairs.clone(),
            _ => panic!("[{desc}] digest is not a map: {digest:?}"),
        };
        // Look a key up in the digest map. `documentation` is the only
        // key the probe emits conditionally; every other key in
        // `BaseDigest` is unconditional, so its call site does
        // `.expect(...)` rather than `if let Some(..)`. An `if let` on an
        // unconditional key would silently disable the whole assertion
        // block the day the probe renames or drops it -- which is exactly
        // the failure these value-level assertions were added to close.
        // The `undefined` sentinel (an absent, stripped, or encrypted
        // chunk) is the only sanctioned skip path.
        let get = |name: &str| -> Option<Term> {
            map.iter().find_map(|(k, v)| match k {
                Term::Atom(a) if a.as_str() == name => Some(v.clone()),
                _ => None,
            })
        };

        // -----------------------------------------------------------------
        // Atom table: oracle provides [{Index :: integer, Atom :: atom}].
        // We assert each oracle (Index, Atom) pair matches our atoms() at
        // index-1 (1-based -> 0-based).
        // -----------------------------------------------------------------
        let atoms_term = get("atoms").expect("oracle missing `atoms` key");
        let oracle_atoms = list_elements(&atoms_term, "atoms list");
        let our_atoms = parsed.atoms();
        assert_eq!(
            our_atoms.len(),
            oracle_atoms.len(),
            "[{desc}] atom-count mismatch: ours {}, oracle {}",
            our_atoms.len(),
            oracle_atoms.len()
        );
        // Track which ordinals the oracle references so equal counts plus
        // repeated references cannot pass for complete unique coverage.
        let mut seen_atoms = vec![false; our_atoms.len()];
        for pair_term in &oracle_atoms {
            let pair = match pair_term {
                Term::Tuple(t) if t.len() == 2 => t,
                _ => panic!("[{desc}] atoms entry not a 2-tuple: {pair_term:?}"),
            };
            let idx = as_u32(&pair[0], "atom index");
            let name = as_atom_str(&pair[1], "atom name");
            let our_idx = (idx as usize) - 1; // beam_lib emits 1-based.
            assert!(
                !seen_atoms[our_idx],
                "[{desc}] oracle references atom index {idx} more than once"
            );
            seen_atoms[our_idx] = true;
            assert_eq!(
                our_atoms[our_idx].as_str(),
                name,
                "[{desc}] atom[{idx}] mismatch: ours {:?}, oracle {:?}",
                our_atoms[our_idx].as_str(),
                name
            );
        }

        // -----------------------------------------------------------------
        // Exports: oracle provides [{Atom, Arity, Label}]. Verify the
        // oracle rows and our exports() output are the same multiset:
        // each oracle row consumes one matching our-row, so count
        // equality plus membership cannot hide a duplicate.
        // -----------------------------------------------------------------
        let exports_term = get("exports").expect("oracle missing `exports` key");
        let oracle_exports = list_elements(&exports_term, "exports list");
        let our_exports = parsed.exports().expect("exports decode");
        assert_eq!(
            our_exports.len(),
            oracle_exports.len(),
            "[{desc}] export-count mismatch: ours {}, oracle {}",
            our_exports.len(),
            oracle_exports.len()
        );
        let mut consumed_exports: Vec<bool> = vec![false; our_exports.len()];
        for triple_term in &oracle_exports {
            let t = match triple_term {
                Term::Tuple(t) if t.len() == 3 => t,
                _ => panic!("[{desc}] exports entry not a 3-tuple: {triple_term:?}"),
            };
            let name = as_atom_str(&t[0], "export name");
            let arity = as_u32(&t[1], "export arity");
            let label = as_u32(&t[2], "export label");
            let match_idx = our_exports.iter().enumerate().position(|(i, e)| {
                !consumed_exports[i]
                    && e.name.as_str() == name
                    && e.arity == arity
                    && e.label == label
            });
            assert!(
                match_idx.is_some(),
                "[{desc}] export ({name}, {arity}, label={label}) absent from our exports: {our_exports:?}"
            );
            if let Some(i) = match_idx {
                consumed_exports[i] = true;
            }
        }

        // -----------------------------------------------------------------
        // Imports: oracle provides [{Module, Function, Arity}]. Same
        // multiset comparison as exports.
        // -----------------------------------------------------------------
        let imports_term = get("imports").expect("oracle missing `imports` key");
        let oracle_imports = list_elements(&imports_term, "imports list");
        let our_imports = parsed.imports().expect("imports decode");
        assert_eq!(
            our_imports.len(),
            oracle_imports.len(),
            "[{desc}] import-count mismatch: ours {}, oracle {}",
            our_imports.len(),
            oracle_imports.len()
        );
        let mut consumed_imports: Vec<bool> = vec![false; our_imports.len()];
        for triple_term in &oracle_imports {
            let t = match triple_term {
                Term::Tuple(t) if t.len() == 3 => t,
                _ => panic!("[{desc}] imports entry not a 3-tuple: {triple_term:?}"),
            };
            let module = as_atom_str(&t[0], "import module");
            let func = as_atom_str(&t[1], "import function");
            let arity = as_u32(&t[2], "import arity");
            let match_idx = our_imports.iter().enumerate().position(|(i, imp)| {
                !consumed_imports[i]
                    && imp.module.as_str() == module
                    && imp.name.as_str() == func
                    && imp.arity == arity
            });
            assert!(
                match_idx.is_some(),
                "[{desc}] import ({module}:{func}/{arity}) absent from our imports: {our_imports:?}"
            );
            if let Some(i) = match_idx {
                consumed_imports[i] = true;
            }
        }

        // -----------------------------------------------------------------
        // Locals: oracle provides [{Atom, Arity, Label}], same shape as
        // exports. May be empty. Same multiset comparison as exports.
        // -----------------------------------------------------------------
        let locals_term = get("locals").expect("oracle missing `locals` key");
        let oracle_locals = list_elements(&locals_term, "locals list");
        let our_locals = parsed.locals().expect("locals decode");
        assert_eq!(
            our_locals.len(),
            oracle_locals.len(),
            "[{desc}] local-count mismatch: ours {}, oracle {}",
            our_locals.len(),
            oracle_locals.len()
        );
        let mut consumed_locals: Vec<bool> = vec![false; our_locals.len()];
        for triple_term in &oracle_locals {
            let t = match triple_term {
                Term::Tuple(t) if t.len() == 3 => t,
                _ => panic!("[{desc}] locals entry not a 3-tuple: {triple_term:?}"),
            };
            let name = as_atom_str(&t[0], "local name");
            let arity = as_u32(&t[1], "local arity");
            let label = as_u32(&t[2], "local label");
            let match_idx = our_locals.iter().enumerate().position(|(i, l)| {
                !consumed_locals[i]
                    && l.name.as_str() == name
                    && l.arity == arity
                    && l.label == label
            });
            assert!(
                match_idx.is_some(),
                "[{desc}] local ({name}, {arity}, label={label}) absent from our locals"
            );
            if let Some(i) = match_idx {
                consumed_locals[i] = true;
            }
        }

        // -----------------------------------------------------------------
        // Attributes: oracle decodes the raw "Attr" chunk via
        // binary_to_term so both sides hold the same ETF term (wire order,
        // not beam_lib's sorted/grouped normalisation). Compare directly.
        // The probe emits the atom `undefined` when the chunk is absent;
        // our decoder must then return None too -- an accessor that
        // produces a value the oracle calls absent is a real divergence.
        // -----------------------------------------------------------------
        let attr_term = get("attributes").expect("oracle missing `attributes` key");
        if !matches!(&attr_term, Term::Atom(a) if a.as_str() == "undefined") {
            let our_attr = parsed
                .attributes()
                .unwrap_or_else(|| panic!("[{desc}] Attr chunk absent but oracle has attributes"))
                .unwrap_or_else(|e| panic!("[{desc}] Attr ETF decode failed: {e:?}"));
            assert!(
                terms_match_unordered_maps(&our_attr, &attr_term),
                "[{desc}] attributes mismatch:\n ours: {our_attr:?}\n oracle: {attr_term:?}"
            );
        } else {
            assert!(
                parsed.attributes().is_none(),
                "[{desc}] oracle has no attributes but our Attr accessor returned Some"
            );
        }

        // -----------------------------------------------------------------
        // Compile_info: same raw-binary approach as attributes. beam_lib
        // returns binary_to_term(Chunk) with no normalisation for CInf, so
        // direct comparison is exact.
        // -----------------------------------------------------------------
        let cinf_term = get("compile_info").expect("oracle missing `compile_info` key");
        if !matches!(&cinf_term, Term::Atom(a) if a.as_str() == "undefined") {
            let our_cinf = parsed
                .compile_info()
                .unwrap_or_else(|| panic!("[{desc}] CInf chunk absent but oracle has compile_info"))
                .unwrap_or_else(|e| panic!("[{desc}] CInf ETF decode failed: {e:?}"));
            assert!(
                terms_match_unordered_maps(&our_cinf, &cinf_term),
                "[{desc}] compile_info mismatch:\n ours: {our_cinf:?}\n oracle: {cinf_term:?}"
            );
        } else {
            assert!(
                parsed.compile_info().is_none(),
                "[{desc}] oracle has no compile_info but our CInf accessor returned Some"
            );
        }

        // -----------------------------------------------------------------
        // Debug info: oracle decodes the raw "Dbgi" chunk via
        // binary_to_term, giving the wire tuple `{debug_info_v1, Backend,
        // Data}`. Reading the raw binary bypasses beam_lib's
        // `anno_from_term/1`, which rewrites the `erl_abstract_code` form
        // list's location annotations and would make a value comparison
        // against our decoder meaningless. Our `dbgi()` splits the wire
        // tuple by backend, so rebuild the `Data` term per variant before
        // comparing. The probe emits `undefined` for an absent, empty
        // (`+strip`), or encrypted payload -- none of which is an ETF blob.
        // -----------------------------------------------------------------
        let dbgi_term = get("debug_info").expect("oracle missing `debug_info` key");
        if !matches!(&dbgi_term, Term::Atom(a) if a.as_str() == "undefined") {
            let wire = match &dbgi_term {
                Term::Tuple(t) if t.len() == 3 => t,
                _ => panic!("[{desc}] debug_info is not a 3-tuple: {dbgi_term:?}"),
            };
            assert_eq!(
                as_atom_str(&wire[0], "dbgi tag"),
                "debug_info_v1",
                "[{desc}] debug_info tag is not debug_info_v1"
            );
            let oracle_backend = as_atom_str(&wire[1], "dbgi backend");
            let our_dbgi = parsed
                .dbgi()
                .unwrap_or_else(|| panic!("[{desc}] Dbgi chunk absent but oracle has debug_info"))
                .unwrap_or_else(|e| panic!("[{desc}] Dbgi decode failed: {e:?}"));
            let (our_backend, our_data) = match our_dbgi {
                DebugInfo::Erlang {
                    abstract_code,
                    compile_opts,
                } => (
                    "erl_abstract_code".to_string(),
                    Term::Tuple(vec![abstract_code, compile_opts]),
                ),
                DebugInfo::Elixir {
                    version,
                    metadata,
                    specs,
                } => (
                    "elixir_erl".to_string(),
                    Term::Tuple(vec![Term::Atom(version), metadata, specs]),
                ),
                DebugInfo::Other { backend, data } => (backend.as_str().to_string(), data),
                other => panic!("[{desc}] oracle has a decodable Dbgi but ours is {other:?}"),
            };
            assert_eq!(
                our_backend, oracle_backend,
                "[{desc}] debug_info backend mismatch"
            );
            assert!(
                terms_match_unordered_maps(&our_data, &wire[2]),
                "[{desc}] debug_info payload mismatch:\n ours: {our_data:?}\n oracle: {:?}",
                wire[2]
            );
        }

        // -----------------------------------------------------------------
        // Literals: `LitT` is not a bare ETF blob (marker word plus an
        // optionally zlib-compressed body of length-prefixed blobs), so
        // the oracle uses beam_lib's `literals` structural decode. It
        // yields `[{Index, Term}]` with contiguous 0-based indices, which
        // line up with our `literals()` Vec positions.
        // -----------------------------------------------------------------
        let lits_term = get("literals").expect("oracle missing `literals` key");
        if !matches!(&lits_term, Term::Atom(a) if a.as_str() == "undefined") {
            let oracle_lits = list_elements(&lits_term, "literals list");
            let our_lits = parsed
                .literals()
                .unwrap_or_else(|| panic!("[{desc}] LitT chunk absent but oracle has literals"))
                .unwrap_or_else(|e| panic!("[{desc}] LitT decode failed: {e:?}"));
            assert_eq!(
                our_lits.len(),
                oracle_lits.len(),
                "[{desc}] literal-count mismatch: ours {}, oracle {}",
                our_lits.len(),
                oracle_lits.len()
            );
            // The oracle ordinals must form a complete unique inventory of
            // our literal table, not merely land in range individually.
            let mut seen_lits = vec![false; our_lits.len()];
            for pair_term in &oracle_lits {
                let pair = match pair_term {
                    Term::Tuple(t) if t.len() == 2 => t,
                    _ => panic!("[{desc}] literals entry not a 2-tuple: {pair_term:?}"),
                };
                let idx = as_u32(&pair[0], "literal index") as usize;
                assert!(
                    idx < our_lits.len(),
                    "[{desc}] oracle literal index {idx} out of range for our {} literals",
                    our_lits.len()
                );
                assert!(
                    !seen_lits[idx],
                    "[{desc}] oracle references literal index {idx} more than once"
                );
                seen_lits[idx] = true;
                assert!(
                    terms_match_unordered_maps(&our_lits[idx], &pair[1]),
                    "[{desc}] literal[{idx}] mismatch:\n ours: {:?}\n oracle: {:?}",
                    our_lits[idx],
                    pair[1]
                );
            }
        } else {
            assert!(
                parsed.literals().is_none(),
                "[{desc}] oracle has no literals but our LitT accessor returned Some"
            );
        }

        // -----------------------------------------------------------------
        // Chunk-id list: oracle gives raw 4-byte chunk ids in order.
        // Cross-check that our chunk index covers the same set (order can
        // vary if the same chunk id appears more than once -- not the case
        // for any well-formed BEAM, but the assertion is on set equality).
        // -----------------------------------------------------------------
        let ids_term = get("chunk_ids").expect("oracle missing `chunk_ids` key");
        let oracle_ids = list_elements(&ids_term, "chunk_ids list");
        let oracle_id_strings: std::collections::BTreeSet<String> = oracle_ids
            .iter()
            .map(|t| match t {
                Term::Binary(b) => String::from_utf8_lossy(b).into_owned(),
                _ => panic!("[{desc}] chunk id not a binary: {t:?}"),
            })
            .collect();
        let our_id_strings: std::collections::BTreeSet<String> = parsed
            .chunks()
            .iter()
            .map(|c| String::from_utf8_lossy(&c.id).into_owned())
            .collect();
        assert_eq!(
            our_id_strings, oracle_id_strings,
            "[{desc}] chunk-id set mismatch: ours {our_id_strings:?}, oracle {oracle_id_strings:?}"
        );

        // -----------------------------------------------------------------
        // module_md5: oracle records beam_lib:md5/1 as a hex string.
        // Assert our ParsedBeam::module_md5() produces the same 16 bytes.
        // -----------------------------------------------------------------
        let md5_term = get("module_md5").expect("oracle missing `module_md5` key");
        // bin_to_hex/1 in the probe emits each byte as a 2-char list
        // [HiNibble, LoNibble], so the MD5 arrives as a list of 16
        // 2-char charlists. Flatten the outer list -> inner charlists
        // -> chars to reconstruct the full 32-char hex string.
        let oracle_hex = match &md5_term {
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                let mut hex = String::with_capacity(32);
                for byte_pair in elements {
                    match byte_pair {
                        Term::List {
                            elements: pair,
                            tail,
                        } if matches!(**tail, Term::Nil) && pair.len() == 2 => {
                            for ch_term in pair {
                                match ch_term {
                                    Term::SmallInteger(n) => hex.push(*n as char),
                                    _ => panic!(
                                        "[{desc}] module_md5 nibble not SmallInt: {ch_term:?}"
                                    ),
                                }
                            }
                        }
                        _ => panic!(
                            "[{desc}] module_md5 byte pair has unexpected shape: {byte_pair:?}"
                        ),
                    }
                }
                hex
            }
            _ => panic!("[{desc}] module_md5 term has unexpected shape: {md5_term:?}"),
        };
        let our_bytes = parsed.module_md5();
        let our_hex: String = our_bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            our_hex, oracle_hex,
            "[{desc}] module_md5 mismatch: ours {our_hex}, oracle {oracle_hex}"
        );

        // -----------------------------------------------------------------
        // documentation: oracle decodes the Docs chunk's ETF blob and emits
        // the resulting term verbatim. The probe omits the key for entries
        // without a Docs chunk, so the fixture's own chunk inventory decides
        // whether the comparison must run.
        // -----------------------------------------------------------------
        match (get("documentation"), parsed.documentation()) {
            (None, None) => {}
            (Some(_), None) => {
                panic!("[{desc}] Docs chunk absent but oracle has documentation")
            }
            (None, Some(_)) => {
                panic!("[{desc}] fixture has a Docs chunk but oracle has no documentation")
            }
            (Some(docs_term), Some(our_docs)) => {
                let our_docs =
                    our_docs.unwrap_or_else(|e| panic!("[{desc}] Docs ETF decode failed: {e:?}"));
                // Docs payloads embed maps whose Vec<(K, V)> ordering depends on
                // beam_lib's binary_to_term order vs ours; compare structurally
                // with map values treated as multisets.
                assert!(
                    terms_match_unordered_maps(&our_docs, &docs_term),
                    "[{desc}] documentation mismatch:\n ours: {our_docs:?}\n oracle: {docs_term:?}"
                );
            }
        }
    }
}
