#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential verification of `dreamvm-core-code`'s `load_beam_module` and `CodeServer`
//! `SPACE_LITERAL` relocation against `tests/oracles/loader_oracle.toml`
//! (`8` OTP 29.1.2 `.beam` fixtures: module metadata, exports, functions, imports, locals,
//! attributes, compile_info, and `LitT` `SPACE_LITERAL` canonical terms).
//!
//! The oracle is structural: it pins chunk tables, function names, arities, entry
//! labels, instruction counts, and relocated literal roots. Lowered operand
//! fidelity (register, branch, and immediate encodings) is exercised by the
//! executable differentials, not here.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dreamvm_core_code::beam_loader::{BeamLoadError, load_beam_module};
use dreamvm_core_code::{CodeModule, CodeServer};
use dreamvm_core_heap::binary::{read_binary, read_bits_be_u64};
use dreamvm_core_heap::literal_pool::LiteralSnapshot;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_heap::{AllocCategory, Code, TurnRead};
use dreamvm_core_word::{
    AtomTable, BIG_INT_FLAG_NEGATIVE, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW, FrozenAtomBase,
    HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_REFC_BIN,
    HDR_SUB_BIN, HeaderWord, IsolateAtomDeltaPolicy, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_etf::{BigInt, BitBinary, EtfFloat, Export, Sign, Term};
use erly_symbols::Atom;

static CODE_ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn loader_oracle_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracles/loader_oracle.toml")
}

fn fixture_beam_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures")
        .join(format!("{name}.beam"))
}

#[test]
fn binary_match_unit_256_exceeds_the_compact_descriptor() {
    let bytes = std::fs::read(fixture_beam_path("loader_binary_unit_256")).unwrap();
    assert!(matches!(
        load_beam_module(&bytes, &AtomTable::with_bootstrap()),
        Err(BeamLoadError::ImplementationLimit {
            op: "bs_get_binary2",
            what: "unit",
        })
    ));
}

#[test]
fn external_fun_names_use_the_loader_atom_policy() {
    let _guard = CODE_ORIGIN_LOCK.lock().unwrap();
    let bytes = std::fs::read(fixture_beam_path("convergence_apply_identity")).unwrap();
    let base = FrozenAtomBase::from_beam_iff_slices([bytes.as_slice()]).unwrap();
    let rejected_name = "convergence_fun_identity";
    assert!(base.lookup(rejected_name).is_none());

    let admitted = Arc::new(base.extend_with_atoms([rejected_name, "error"]).unwrap());
    load_beam_module(&bytes, &AtomTable::with_frozen_base(admitted)).unwrap();

    let base = Arc::new(base.extend_with_atoms(["error"]).unwrap());
    let atoms = AtomTable::with_split_isolate(
        base,
        IsolateAtomDeltaPolicy {
            max_delta_atoms: 0,
            charge_bytes: None,
            on_exhausted: None,
        },
    );
    let result = load_beam_module(&bytes, &atoms);
    assert!(matches!(result, Err(BeamLoadError::AtomTableFull(_))));
    assert!(atoms.lookup(rejected_name).is_none());
}

#[test]
fn loader_oracle_otp29_matches_all_8_fixtures_including_relocated_space_literal_terms() {
    let _guard = CODE_ORIGIN_LOCK.lock().unwrap();
    let baseline_code = Code::live_bytes();
    {
        let oracle_src = std::fs::read_to_string(loader_oracle_path())
            .expect("loader_oracle.toml must be readable");
        let oracle: toml::Value =
            toml::from_str(&oracle_src).expect("loader_oracle.toml must parse");
        let otp_ver = oracle
            .get("provenance")
            .and_then(|p| p.get("otp_version"))
            .and_then(toml::Value::as_str);
        assert_eq!(otp_ver, Some("29.1.2"));

        let fixtures = oracle
            .get("fixtures")
            .and_then(toml::Value::as_array)
            .expect("loader_oracle.toml must have [[fixtures]]");
        assert_eq!(
            fixtures.len(),
            8,
            "loader_oracle.toml must contain all 8 fixtures"
        );

        let atoms = AtomTable::with_bootstrap();
        let mut server = CodeServer::new();

        // Register all 8 modules into one shared `CodeServer` so every module after the first
        // exercises `relocate_module_literals` non-zero `SPACE_LITERAL` shifting!
        for expected in fixtures {
            let name = str_field(expected, "fixture", "fixture");
            let bytes = std::fs::read(fixture_beam_path(name))
                .unwrap_or_else(|e| panic!("failed to read {name}.beam: {e}"));
            let parsed = load_beam_module(&bytes, &atoms)
                .unwrap_or_else(|e| panic!("{name}.beam must load cleanly: {e:?}"));
            server.register_module(parsed);
        }

        for expected in fixtures {
            let fixture = str_field(expected, "fixture", "fixture");
            let mod_name = str_field(expected, "module", fixture);
            let module = server
                .get_active(atoms.intern(mod_name))
                .unwrap_or_else(|| panic!("{mod_name} must be active in CodeServer"));
            verify_fixture(fixture, module, &server.global_literals(), &atoms, expected);
        }
    }
    assert_eq!(Code::live_bytes(), baseline_code);
}

fn verify_fixture(
    fixture: &str,
    module: &CodeModule,
    literals: &LiteralSnapshot,
    atoms: &AtomTable,
    expected: &toml::Value,
) {
    assert_eq!(
        atoms.resolve(module.name_atom).as_deref(),
        Some(str_field(expected, "module", fixture)),
        "{fixture}: module name mismatch"
    );

    // 1. Exports (sorted by `(name, arity)` matching `beam_disasm:file/1`).
    let exp_expected = array_field(expected, "exports", fixture);
    let mut actual_exports: Vec<(String, u32, u32)> = module
        .exports_table
        .iter()
        .map(|e| {
            (
                atoms.resolve(e.fun_atom).unwrap_or_default(),
                e.arity,
                e.label,
            )
        })
        .collect();
    actual_exports.sort_by(|a, b| (a.0.as_str(), a.1).cmp(&(b.0.as_str(), b.1)));
    assert_eq!(
        actual_exports.len(),
        exp_expected.len(),
        "{fixture}: export count mismatch"
    );
    for (i, (act, exp)) in actual_exports.iter().zip(exp_expected).enumerate() {
        let ctx = format!("{fixture}: export {i}");
        assert_eq!(act.0, str_field(exp, "name", &ctx), "{ctx}: name");
        assert_eq!(act.1 as u64, int_field(exp, "arity", &ctx), "{ctx}: arity");
        assert_eq!(act.2 as u64, int_field(exp, "entry", &ctx), "{ctx}: entry");
    }

    // 2. Functions (chunk order: `name`, `arity`, `entry` label, `instruction_count`).
    let fn_expected = array_field(expected, "functions", fixture);
    assert_eq!(
        module.disasm_functions.len(),
        fn_expected.len(),
        "{fixture}: function count mismatch"
    );
    for (i, (act, exp)) in module.disasm_functions.iter().zip(fn_expected).enumerate() {
        let ctx = format!("{fixture}: function {i}");
        let name = atoms.resolve(act.fun_atom).unwrap_or_default();
        assert_eq!(name, str_field(exp, "name", &ctx), "{ctx}: name");
        assert_eq!(
            act.arity as u64,
            int_field(exp, "arity", &ctx),
            "{ctx}: arity"
        );
        assert_eq!(
            act.entry_label as u64,
            int_field(exp, "entry", &ctx),
            "{ctx}: entry"
        );
        assert_eq!(
            act.raw_insn_count as u64,
            int_field(exp, "instruction_count", &ctx),
            "{ctx}: instruction_count"
        );
    }

    // 3. Imports (`ImpT` order is load-bearing).
    let imp_expected = table_array_field(expected, "imports");
    assert_eq!(
        module.imports_table.len(),
        imp_expected.len(),
        "{fixture}: import count mismatch"
    );
    for (i, (act, exp)) in module.imports_table.iter().zip(imp_expected).enumerate() {
        let ctx = format!("{fixture}: import {i}");
        let m_str = atoms.resolve(act.mod_atom).unwrap_or_default();
        let f_str = atoms.resolve(act.fun_atom).unwrap_or_default();
        assert_eq!(
            (m_str.as_str(), f_str.as_str(), act.arity as u64),
            (
                str_field(exp, "module", &ctx),
                str_field(exp, "name", &ctx),
                int_field(exp, "arity", &ctx),
            ),
            "{ctx}: import mismatch"
        );
    }

    // 4. Locals (sorted by `(name, arity)` matching `beam_lib:chunks(LocT)`).
    let loc_expected = table_array_field(expected, "locals");
    let mut actual_locals: Vec<(String, u32, u32)> = module
        .locals_table
        .iter()
        .map(|l| {
            (
                atoms.resolve(l.fun_atom).unwrap_or_default(),
                l.arity,
                l.label,
            )
        })
        .collect();
    actual_locals.sort_by(|a, b| (a.0.as_str(), a.1).cmp(&(b.0.as_str(), b.1)));
    assert_eq!(
        actual_locals.len(),
        loc_expected.len(),
        "{fixture}: local count mismatch"
    );
    for (i, (act, exp)) in actual_locals.iter().zip(loc_expected).enumerate() {
        let ctx = format!("{fixture}: local {i}");
        assert_eq!(
            (act.0.as_str(), act.1 as u64, act.2 as u64),
            (
                str_field(exp, "name", &ctx),
                int_field(exp, "arity", &ctx),
                int_field(exp, "entry", &ctx),
            ),
            "{ctx}: local mismatch"
        );
    }

    // 5. `SPACE_LITERAL` canonical term projection (`attributes`, `compile_info`, and `literals`!).
    // The code server's snapshot holds every loaded module's literals.
    let owner = RegionOwner::with_literals(8, 8, literals.clone());
    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            let attr_term = raw_word_to_etf_lit(read, atoms, module.attributes_lit);
            assert_eq!(
                canonical(&attr_term),
                str_field(expected, "attributes", fixture),
                "{fixture}: relocated SPACE_LITERAL attributes differ from OTP"
            );

            let cinf_term = raw_word_to_etf_lit(read, atoms, module.compile_info_lit);
            assert_eq!(
                canonical(&cinf_term),
                str_field(expected, "compile_info", fixture),
                "{fixture}: relocated SPACE_LITERAL compile_info differ from OTP"
            );

            let exp_lits = array_field(expected, "literals", fixture);
            assert_eq!(
                module.lit_table_roots.len(),
                exp_lits.len(),
                "{fixture}: LitT count mismatch"
            );
            for (i, (&lit_w, exp_val)) in module.lit_table_roots.iter().zip(exp_lits).enumerate() {
                let term = raw_word_to_etf_lit(read, atoms, lit_w);
                assert_eq!(
                    canonical(&term),
                    exp_val.as_str().expect("literal string"),
                    "{fixture}: relocated SPACE_LITERAL LitT[{i}] differs from OTP"
                );
            }
        })
        .expect("TurnRead over literal_pool");
}

fn raw_word_to_etf_lit(read: &TurnRead<'_, '_>, atoms: &AtomTable, w: RawWord) -> Term {
    if w.is_nil() {
        return Term::Nil;
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return Term::Tuple(Vec::new());
    }
    if let Some(sm) = w.as_small() {
        return if let Ok(u) = u8::try_from(sm) {
            Term::SmallInteger(u)
        } else if let Ok(i) = i32::try_from(sm) {
            Term::Integer(i)
        } else {
            let sign = if sm < 0 {
                Sign::Negative
            } else {
                Sign::Positive
            };
            let mut mag = sm.unsigned_abs();
            let mut digits = Vec::new();
            while mag > 0 {
                digits.push((mag & 0xFF) as u8);
                mag >>= 8;
            }
            Term::BigInt(BigInt { sign, digits })
        };
    }
    if let Some(a_id) = w.as_atom() {
        let s = atoms.resolve(a_id).unwrap_or_default();
        return Term::Atom(s.parse::<Atom>().expect("valid atom"));
    }
    if w.tag() == TAG_CONS {
        let mut elems = Vec::new();
        let mut cur = w;
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                panic!(
                    "loader oracle cannot read the cons cell at {cur:?}: invalid literal ownership"
                );
            };
            elems.push(raw_word_to_etf_lit(read, atoms, h.raw()));
            cur = t.raw();
        }
        let tail = raw_word_to_etf_lit(read, atoms, cur);
        return Term::List {
            elements: elems,
            tail: Box::new(tail),
        };
    }
    if w.tag() == TAG_TUPLE {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let arity = RawWord::header_payload(s[idx].0);
        let elems = (0..arity)
            .map(|i| raw_word_to_etf_lit(read, atoms, s[idx + 1 + i]))
            .collect();
        return Term::Tuple(elems);
    }
    if w.tag() == TAG_BOXED {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = HeaderWord(s[idx].0);
        match hdr.subtag_raw() {
            HDR_BIG_INT => {
                let is_neg = (hdr.flags() & BIG_INT_FLAG_NEGATIVE) != 0;
                let n_limbs = hdr.payload();
                let mut digits = Vec::with_capacity(n_limbs * 8);
                for l in 0..n_limbs {
                    digits.extend_from_slice(&s[idx + 1 + l].0.to_le_bytes());
                }
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                return Term::BigInt(BigInt {
                    sign: if is_neg {
                        Sign::Negative
                    } else {
                        Sign::Positive
                    },
                    digits,
                });
            }
            HDR_FLOAT => {
                let f = f64::from_bits(s[idx + 1].0);
                return Term::Float(EtfFloat::try_from(f).expect("finite float"));
            }
            HDR_HEAP_BIN | HDR_REFC_BIN => {
                let bv = read_binary(read, read.brand(w)).expect("aligned binary");
                return Term::Binary(bv.as_slice().to_vec());
            }
            HDR_SUB_BIN => {
                if let Some(bv) = read_binary(read, read.brand(w)) {
                    return Term::Binary(bv.as_slice().to_vec());
                }
                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr.0);
                let byte_len = s[idx + 3].0 as usize;
                let total_bits = byte_len * 8 + (bit_len_rem as usize);
                let mut bytes = Vec::with_capacity(byte_len + 1);
                let mut pos = 0usize;
                while pos + 8 <= total_bits {
                    let b = read_bits_be_u64(read, read.brand(w), pos, 8).unwrap_or_else(|| {
                        panic!(
                            "loader oracle cannot read sub-binary bits at byte {}",
                            pos / 8
                        )
                    }) as u8;
                    bytes.push(b);
                    pos += 8;
                }
                let rem = (total_bits - pos) as u8;
                let last = if rem == 0 {
                    0
                } else {
                    read_bits_be_u64(read, read.brand(w), pos, rem as usize).unwrap_or_else(|| {
                        panic!(
                            "loader oracle cannot read sub-binary tail bits at byte {}",
                            pos / 8
                        )
                    }) as u8
                };
                bytes.push(last << (8 - rem));
                return Term::BitBinary(BitBinary::new(bytes, rem).expect("bit binary"));
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let raw_pairs = collect_map_pairs(read, w);
                let pairs = raw_pairs
                    .into_iter()
                    .map(|(k, v)| {
                        (
                            raw_word_to_etf_lit(read, atoms, k),
                            raw_word_to_etf_lit(read, atoms, v),
                        )
                    })
                    .collect();
                return Term::Map(pairs);
            }
            HDR_CLOSURE if (hdr.flags() & CLOSURE_FLAG_EXT_FUN) != 0 => {
                let packed = s[idx + 1].0;
                let m = atoms.resolve((packed >> 32) as u32).unwrap_or_default();
                let f = atoms.resolve(packed as u32).unwrap_or_default();
                let ar = s[idx + 2].as_small().unwrap_or(0) as u8;
                return Term::Export(Export {
                    module: m.parse().unwrap(),
                    function: f.parse().unwrap(),
                    arity: ar,
                });
            }
            _ => {}
        }
    }
    panic!("unsupported literal word in loader oracle: {w:?}");
}

fn canonical(term: &Term) -> String {
    let mut out = String::new();
    write_canonical(&mut out, term);
    out
}

fn write_canonical(out: &mut String, term: &Term) {
    match term {
        Term::SmallInteger(v) => {
            let _ = write!(out, "i({v:X})");
        }
        Term::Integer(v) => {
            if *v < 0 {
                let _ = write!(out, "i(-{:X})", v.unsigned_abs());
            } else {
                let _ = write!(out, "i({v:X})");
            }
        }
        Term::BigInt(v) => {
            out.push_str("i(");
            if v.sign == Sign::Negative {
                out.push('-');
            }
            let mut digits = v.digits.iter().rev().skip_while(|&&b| b == 0);
            match digits.next() {
                None => out.push('0'),
                Some(first) => {
                    let _ = write!(out, "{first:X}");
                    for b in digits {
                        let _ = write!(out, "{b:02X}");
                    }
                }
            }
            out.push(')');
        }
        Term::Float(v) => {
            let _ = write!(out, "f({:X})", v.value().to_bits());
        }
        Term::Atom(a) => {
            let _ = write!(out, "a({})", a.as_str());
        }
        Term::Tuple(elems) => {
            out.push_str("t(");
            write_joined(out, elems);
            out.push(')');
        }
        Term::Nil => out.push_str("l()"),
        Term::List { elements, tail } => {
            out.push_str("l(");
            write_joined(out, elements);
            if !matches!(**tail, Term::Nil) {
                out.push('|');
                write_canonical(out, tail);
            }
            out.push(')');
        }
        Term::Binary(bytes) => {
            out.push_str("b(");
            for b in bytes {
                let _ = write!(out, "{b:02x}");
            }
            out.push(')');
        }
        Term::BitBinary(v) => {
            let bits = match v.bytes().len() {
                0 => 0,
                n => (n - 1) * 8 + usize::from(v.bits_in_last_byte()),
            };
            out.push_str("s(");
            for b in v.bytes() {
                let _ = write!(out, "{b:02x}");
            }
            let _ = write!(out, ",{bits})");
        }
        Term::Map(pairs) => {
            let mut rendered: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}=>{}", canonical(k), canonical(v)))
                .collect();
            rendered.sort();
            let _ = write!(out, "m({})", rendered.join(","));
        }
        other => panic!("loader oracle has no canonical rendering for {other:?}"),
    }
}

fn write_joined(out: &mut String, terms: &[Term]) {
    for (i, t) in terms.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_canonical(out, t);
    }
}

fn str_field<'a>(val: &'a toml::Value, field: &str, ctx: &str) -> &'a str {
    val.get(field)
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("{ctx}: missing string field {field:?}"))
}

fn int_field(val: &toml::Value, field: &str, ctx: &str) -> u64 {
    val.get(field)
        .and_then(toml::Value::as_integer)
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or_else(|| panic!("{ctx}: missing u64 field {field:?}"))
}

fn table_array_field<'a>(val: &'a toml::Value, field: &str) -> &'a [toml::Value] {
    // An absent field is legitimate: the generator omits empty tables. A
    // present field of the wrong type is a malformed oracle.
    match val.get(field) {
        None => &[],
        Some(toml::Value::Array(items)) => items.as_slice(),
        Some(other) => panic!("oracle table field {field:?} must be an array, got {other:?}"),
    }
}

fn array_field<'a>(val: &'a toml::Value, field: &str, ctx: &str) -> &'a [toml::Value] {
    val.get(field)
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_else(|| panic!("{ctx}: missing array field {field:?}"))
}
