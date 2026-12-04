//! Deterministic synthesis of loadable companion `.beam` stubs and
//! `-dreamvm_spec_verified` attribute stamping.
//!
//! Pure-Rust, sans-I/O, `#![forbid(unsafe_code)]`. Emits canonical big-endian
//! IFF containers (`FOR1` + `BEAM`) that both [`crate::ParsedBeam::parse`] and
//! stock Erlang/OTP `code:load_binary/3` / `beam_lib:chunks/2` load cleanly.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use erly_etf::{BigInt, Sign, Term, encode_with_prefix};
use erly_symbols::Atom;
use md5::{Digest, Md5};

use crate::{BeamError, Chunk, EncodeError, ParsedBeam, encode_chunks};

const TAG_U: u8 = 0;
const TAG_A: u8 = 2;
const TAG_X: u8 = 3;

const OP_LABEL: u8 = 1;
const OP_FUNC_INFO: u8 = 2;
const OP_INT_CODE_END: u8 = 3;
const OP_MOVE: u8 = 64;
const OP_CALL_EXT_ONLY: u8 = 78;
/// Minimum `OpcodeMax` header value accepted by OTP 25–29 loaders (`beam_load.c`).
const STUB_OPCODE_MAX: u32 = 181;

/// Chunk identifier for DREAM typespec metadata attached to companion stubs.
pub const DRMT_CHUNK_ID: [u8; 4] = *b"DrmT";

/// One exported function stub to emit into a synthesized companion `.beam`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionFnStub {
    /// Exported function name.
    pub name: Atom,
    /// Function arity (`0..=255`).
    pub arity: u8,
    /// Optional serialized DREAM typespec metadata recorded in the `DrmT` chunk.
    pub drmt_spec: Option<Vec<u8>>,
}

/// Specification for synthesizing a companion `.beam` module stub.
#[derive(Debug, Clone, PartialEq)]
pub struct CompanionStubSpec {
    /// Module name atom (written at atom-table index 1).
    pub module: Atom,
    /// Exported stub functions (`module_info/0` and `module_info/1` are
    /// always auto-included if not explicitly listed).
    pub exports: Vec<CompanionFnStub>,
    /// Optional explicit `vsn` integer; when `None`, derived deterministically
    /// from the module name and sorted exports.
    pub vsn: Option<u128>,
    /// Whether to stamp `{dreamvm_spec_verified, [true]}` in the `Attr` chunk.
    pub spec_verified: bool,
    /// Additional module attributes appended to the `Attr` proplist as
    /// `{Key, [Value]}`.
    pub extra_attributes: Vec<(Atom, Term)>,
}

/// Typed errors surfaced by companion `.beam` synthesis and attribute stamping.
#[derive(Debug, Clone)]
pub enum CompanionSynthError {
    /// Two identical `(name, arity)` entries appeared in [`CompanionStubSpec::exports`].
    DuplicateExport {
        /// Duplicate function name.
        name: Atom,
        /// Duplicate function arity.
        arity: u8,
    },
    /// Parsing an input `.beam` container failed.
    InvalidBeam(BeamError),
    /// Re-encoding chunks failed.
    Encode(EncodeError),
    /// An existing `Attr` chunk did not carry a proper attribute proplist.
    InvalidAttributeChunk(String),
}

impl fmt::Display for CompanionSynthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateExport { name, arity } => {
                write!(f, "duplicate companion export {}/{arity}", name.as_str())
            }
            Self::InvalidBeam(err) => write!(f, "invalid BEAM container: {err}"),
            Self::Encode(err) => write!(f, "BEAM chunk encode failed: {err}"),
            Self::InvalidAttributeChunk(msg) => write!(f, "invalid Attr chunk: {msg}"),
        }
    }
}

impl std::error::Error for CompanionSynthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidBeam(err) => Some(err),
            Self::Encode(err) => Some(err),
            Self::DuplicateExport { .. } | Self::InvalidAttributeChunk(_) => None,
        }
    }
}

impl From<BeamError> for CompanionSynthError {
    fn from(value: BeamError) -> Self {
        Self::InvalidBeam(value)
    }
}

impl From<EncodeError> for CompanionSynthError {
    fn from(value: EncodeError) -> Self {
        Self::Encode(value)
    }
}

/// Synthesize a valid, deterministic, loadable `.beam` container for a pure-Rust
/// companion module.
///
/// Every non-`module_info` exported stub raises `erlang:nif_error(companion_stub)`
/// if invoked before a native BIF override binds, while `module_info/0,1` delegate
/// to `erlang:get_module_info/1,2` so OTP `code:load_binary/3`,
/// `beam_lib:chunks/2`, and `Mod:module_info/0,1` work identically to `erlc`-compiled
/// modules.
pub fn synthesize_companion_stub(spec: &CompanionStubSpec) -> Result<Vec<u8>, CompanionSynthError> {
    let mut seen = BTreeSet::new();
    let mut export_map: BTreeMap<(String, u8), CompanionFnStub> = BTreeMap::new();
    for entry in &spec.exports {
        let key = (entry.name.as_str().to_owned(), entry.arity);
        if !seen.insert(key.clone()) {
            return Err(CompanionSynthError::DuplicateExport {
                name: entry.name.clone(),
                arity: entry.arity,
            });
        }
        export_map.insert(key, entry.clone());
    }

    // Ensure OTP standard `module_info/0` and `module_info/1` exports exist.
    let module_info_atom = Atom::known("module_info");
    for arity in [0u8, 1u8] {
        export_map
            .entry((String::from("module_info"), arity))
            .or_insert_with(|| CompanionFnStub {
                name: module_info_atom.clone(),
                arity,
                drmt_spec: None,
            });
    }

    let sorted_exports: Vec<CompanionFnStub> = export_map.into_values().collect();

    // Build 1-based atom table with module name at index 1.
    let mut atoms = AtomTableBuilder::new();
    let mod_idx = atoms.intern(&spec.module);
    debug_assert_eq!(mod_idx, 1);
    let erlang_idx = atoms.intern(&Atom::known("erlang"));
    let nif_error_idx = atoms.intern(&Atom::known("nif_error"));
    let companion_stub_idx = atoms.intern(&Atom::known("companion_stub"));
    let get_module_info_idx = atoms.intern(&Atom::known("get_module_info"));
    let _module_info_idx = atoms.intern(&module_info_atom);

    let mut fn_atom_indices = Vec::with_capacity(sorted_exports.len());
    for stub in &sorted_exports {
        fn_atom_indices.push(atoms.intern(&stub.name));
    }

    let atu8_data = atoms.encode_atu8();

    // ImpT: 0 -> erlang:nif_error/1, 1 -> erlang:get_module_info/1, 2 -> erlang:get_module_info/2.
    let mut impt_data = Vec::with_capacity(4 + 3 * 12);
    impt_data.extend_from_slice(&3u32.to_be_bytes());
    push_triple(&mut impt_data, erlang_idx, nif_error_idx, 1);
    push_triple(&mut impt_data, erlang_idx, get_module_info_idx, 1);
    push_triple(&mut impt_data, erlang_idx, get_module_info_idx, 2);

    // Build Code + ExpT together so entry labels match 1-to-1.
    let num_funcs = sorted_exports.len() as u32;
    let label_count = num_funcs * 2 + 1;
    let mut code_data = Vec::with_capacity(20 + sorted_exports.len() * 20);
    code_data.extend_from_slice(&16u32.to_be_bytes()); // SubSize
    code_data.extend_from_slice(&0u32.to_be_bytes()); // InstructionSet (0)
    code_data.extend_from_slice(&STUB_OPCODE_MAX.to_be_bytes()); // OpcodeMax
    code_data.extend_from_slice(&label_count.to_be_bytes()); // LabelCount
    code_data.extend_from_slice(&num_funcs.to_be_bytes()); // FunctionCount

    let mut expt_data = Vec::with_capacity(4 + sorted_exports.len() * 12);
    expt_data.extend_from_slice(&num_funcs.to_be_bytes());

    for (i, (stub, &fn_idx)) in sorted_exports.iter().zip(&fn_atom_indices).enumerate() {
        let l_err = (i as u32) * 2 + 1;
        let l_entry = (i as u32) * 2 + 2;

        push_triple(&mut expt_data, fn_idx, u32::from(stub.arity), l_entry);

        // {label, L_err}
        code_data.push(OP_LABEL);
        encode_compact(TAG_U, u64::from(l_err), &mut code_data);
        // {func_info, {atom, Mod}, {atom, Name}, Arity}
        code_data.push(OP_FUNC_INFO);
        encode_compact(TAG_A, u64::from(mod_idx), &mut code_data);
        encode_compact(TAG_A, u64::from(fn_idx), &mut code_data);
        encode_compact(TAG_U, u64::from(stub.arity), &mut code_data);
        // {label, L_entry}
        code_data.push(OP_LABEL);
        encode_compact(TAG_U, u64::from(l_entry), &mut code_data);

        match (stub.name.as_str(), stub.arity) {
            ("module_info", 0) => {
                // {move, {atom, Mod}, {x, 0}}
                code_data.push(OP_MOVE);
                encode_compact(TAG_A, u64::from(mod_idx), &mut code_data);
                encode_compact(TAG_X, 0, &mut code_data);
                // {call_ext_only, 1, {extfunc, erlang, get_module_info, 1}}
                code_data.push(OP_CALL_EXT_ONLY);
                encode_compact(TAG_U, 1, &mut code_data);
                encode_compact(TAG_U, 1, &mut code_data);
            }
            ("module_info", 1) => {
                // {move, {x, 0}, {x, 1}}
                code_data.push(OP_MOVE);
                encode_compact(TAG_X, 0, &mut code_data);
                encode_compact(TAG_X, 1, &mut code_data);
                // {move, {atom, Mod}, {x, 0}}
                code_data.push(OP_MOVE);
                encode_compact(TAG_A, u64::from(mod_idx), &mut code_data);
                encode_compact(TAG_X, 0, &mut code_data);
                // {call_ext_only, 2, {extfunc, erlang, get_module_info, 2}}
                code_data.push(OP_CALL_EXT_ONLY);
                encode_compact(TAG_U, 2, &mut code_data);
                encode_compact(TAG_U, 2, &mut code_data);
            }
            _ => {
                // {move, {atom, companion_stub}, {x, 0}}
                code_data.push(OP_MOVE);
                encode_compact(TAG_A, u64::from(companion_stub_idx), &mut code_data);
                encode_compact(TAG_X, 0, &mut code_data);
                // {call_ext_only, 1, {extfunc, erlang, nif_error, 1}}
                code_data.push(OP_CALL_EXT_ONLY);
                encode_compact(TAG_U, 1, &mut code_data);
                encode_compact(TAG_U, 0, &mut code_data);
            }
        }
    }
    code_data.push(OP_INT_CODE_END);

    // Deterministic vsn if caller did not supply one.
    let vsn = spec
        .vsn
        .unwrap_or_else(|| compute_deterministic_vsn(&spec.module, &sorted_exports));
    let mut attrs = vec![
        make_attr_pair(Atom::known("vsn"), vec![etf_u128(vsn)]),
        make_attr_pair(
            Atom::known("dreamvm_companion"),
            vec![Term::Atom(Atom::known("true"))],
        ),
    ];
    if spec.spec_verified {
        attrs.push(make_attr_pair(
            Atom::known("dreamvm_spec_verified"),
            vec![Term::Atom(Atom::known("true"))],
        ));
    }
    for (key, value) in &spec.extra_attributes {
        if matches!(
            key.as_str(),
            "vsn" | "dreamvm_companion" | "dreamvm_spec_verified"
        ) {
            continue;
        }
        attrs.push(make_attr_pair(key.clone(), vec![value.clone()]));
    }
    let attr_data = encode_with_prefix(&etf_proper_list(attrs));

    let cinf_term = etf_proper_list(vec![Term::Tuple(vec![
        Term::Atom(Atom::known("version")),
        etf_charlist("dreamvm-companion"),
    ])]);
    let cinf_data = encode_with_prefix(&cinf_term);

    let mut chunks = vec![
        Chunk {
            id: *b"AtU8",
            data: atu8_data,
        },
        Chunk {
            id: *b"Code",
            data: code_data,
        },
        Chunk {
            id: *b"StrT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"ImpT",
            data: impt_data,
        },
        Chunk {
            id: *b"ExpT",
            data: expt_data,
        },
        Chunk {
            id: *b"Attr",
            data: attr_data,
        },
        Chunk {
            id: *b"CInf",
            data: cinf_data,
        },
    ];

    let drmt_entries: Vec<Term> = sorted_exports
        .iter()
        .filter_map(|stub| {
            stub.drmt_spec.as_ref().map(|bytes| {
                Term::Tuple(vec![
                    Term::Tuple(vec![
                        Term::Atom(stub.name.clone()),
                        Term::SmallInteger(stub.arity),
                    ]),
                    Term::Binary(bytes.clone()),
                ])
            })
        })
        .collect();
    if !drmt_entries.is_empty() {
        chunks.push(Chunk {
            id: DRMT_CHUNK_ID,
            data: encode_with_prefix(&etf_proper_list(drmt_entries)),
        });
    }

    Ok(encode_chunks(&chunks)?)
}

/// Update or remove `{dreamvm_spec_verified, [true]}` in an existing `.beam`
/// module's `Attr` chunk without perturbing `Code`, `ExpT`, `ImpT`, `LitT`,
/// `Dbgi`, or `Docs`.
pub fn stamp_spec_verified(
    beam_bytes: &[u8],
    verified: bool,
) -> Result<Vec<u8>, CompanionSynthError> {
    let parsed = ParsedBeam::parse(beam_bytes)?;
    let mut chunks = parsed.to_chunks();
    // Update every Attr occurrence independently: each occurrence keeps
    // its own attribute proplist (they may differ on a malformed file)
    // with the marker applied, so both the tooling reader (first
    // occurrence) and the executable index (final occurrence) observe
    // their own attributes plus the stamped value.
    let mut saw_attr = false;
    for chunk in chunks.iter_mut().filter(|chunk| chunk.id == *b"Attr") {
        let term = erly_etf::decode_with_prefix(&chunk.data).map_err(|source| {
            CompanionSynthError::InvalidBeam(BeamError::EtfDecode {
                chunk: *b"Attr",
                source,
            })
        })?;
        let mut pairs = decode_attr_proplist(&term)?;
        pairs.retain(|entry| !is_attr_key(entry, "dreamvm_spec_verified"));
        if verified {
            pairs.push(make_attr_pair(
                Atom::known("dreamvm_spec_verified"),
                vec![Term::Atom(Atom::known("true"))],
            ));
        }
        chunk.data = encode_with_prefix(&etf_proper_list(pairs));
        saw_attr = true;
    }
    if !saw_attr && verified {
        let encoded_attr = encode_with_prefix(&etf_proper_list(vec![make_attr_pair(
            Atom::known("dreamvm_spec_verified"),
            vec![Term::Atom(Atom::known("true"))],
        )]));
        let insert_pos = chunks
            .iter()
            .position(|c| c.id == *b"CInf")
            .unwrap_or(chunks.len());
        chunks.insert(
            insert_pos,
            Chunk {
                id: *b"Attr",
                data: encoded_attr,
            },
        );
    }

    Ok(encode_chunks(&chunks)?)
}

/// Inspect a `.beam` module's `Attr` chunk to test whether
/// `dreamvm_spec_verified` is stamped `true`.
pub fn is_spec_verified(beam_bytes: &[u8]) -> Result<bool, BeamError> {
    let parsed = ParsedBeam::parse(beam_bytes)?;
    let Some(attrs_res) = parsed.attributes() else {
        return Ok(false);
    };
    let attrs_term = attrs_res?;
    let pairs = match &attrs_term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        _ => return Ok(false),
    };
    for entry in pairs {
        let Term::Tuple(fields) = entry else {
            continue;
        };
        let [Term::Atom(key), val] = fields.as_slice() else {
            continue;
        };
        if key.as_str() != "dreamvm_spec_verified" {
            continue;
        }
        match val {
            Term::Atom(a) if a.as_str() == "true" => return Ok(true),
            Term::List { elements, tail }
                if matches!(**tail, Term::Nil)
                    && elements
                        .iter()
                        .any(|el| matches!(el, Term::Atom(a) if a.as_str() == "true")) =>
            {
                return Ok(true);
            }
            _ => {}
        }
    }
    Ok(false)
}

/// Read `{behaviour, [...]}` / `{behavior, [...]}` module attributes from a `.beam` `Attr` chunk.
pub fn extract_beam_behaviours(parsed: &ParsedBeam<'_>) -> Result<Vec<Atom>, BeamError> {
    let Some(attrs_res) = parsed.attributes() else {
        return Ok(Vec::new());
    };
    let attrs_term = attrs_res?;
    let pairs = match &attrs_term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        _ => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for entry in pairs {
        let Term::Tuple(fields) = entry else {
            continue;
        };
        let [Term::Atom(key), val] = fields.as_slice() else {
            continue;
        };
        if !matches!(key.as_str(), "behaviour" | "behavior") {
            continue;
        }
        match val {
            Term::Atom(b) => out.push(b.clone()),
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                for el in elements {
                    if let Term::Atom(b) = el {
                        out.push(b.clone());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Read `{optional_callbacks, [{Name, Arity}, ...]}` entries from an Erlang `.beam` `Attr` chunk
/// when present.
pub fn extract_optional_callbacks_attr(
    parsed: &ParsedBeam<'_>,
) -> Result<Vec<(Atom, u8)>, BeamError> {
    let Some(attrs_res) = parsed.attributes() else {
        return Ok(Vec::new());
    };
    let attrs_term = attrs_res?;
    let pairs = match &attrs_term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        _ => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for entry in pairs {
        let Term::Tuple(fields) = entry else {
            continue;
        };
        let [Term::Atom(key), val] = fields.as_slice() else {
            continue;
        };
        if key.as_str() != "optional_callbacks" {
            continue;
        }
        if let Term::List { elements, tail } = val
            && matches!(**tail, Term::Nil)
        {
            for el in elements {
                if let Term::Tuple(pair) = el
                    && let [Term::Atom(name), arity_term] = pair.as_slice()
                    && let Some(arity) = erly_etf::term_to_u64(arity_term)
                    && let Ok(arity_u8) = u8::try_from(arity)
                {
                    out.push((name.clone(), arity_u8));
                }
            }
        }
    }
    Ok(out)
}

struct AtomTableBuilder {
    atoms: Vec<Atom>,
    index_by_name: BTreeMap<String, u32>,
}

impl AtomTableBuilder {
    fn new() -> Self {
        Self {
            atoms: Vec::new(),
            index_by_name: BTreeMap::new(),
        }
    }

    fn intern(&mut self, atom: &Atom) -> u32 {
        if let Some(&idx) = self.index_by_name.get(atom.as_str()) {
            return idx;
        }
        let idx = (self.atoms.len() + 1) as u32;
        self.atoms.push(atom.clone());
        self.index_by_name.insert(atom.as_str().to_owned(), idx);
        idx
    }

    fn encode_atu8(&self) -> Vec<u8> {
        let long_form = self.atoms.iter().any(|a| a.as_str().len() > 255);
        let mut out = Vec::with_capacity(4 + self.atoms.len() * 12);
        if long_form {
            let neg_count = -(self.atoms.len() as i32);
            out.extend_from_slice(&neg_count.to_be_bytes());
            for atom in &self.atoms {
                let bytes = atom.as_str().as_bytes();
                encode_compact(TAG_U, bytes.len() as u64, &mut out);
                out.extend_from_slice(bytes);
            }
        } else {
            out.extend_from_slice(&(self.atoms.len() as u32).to_be_bytes());
            for atom in &self.atoms {
                let bytes = atom.as_str().as_bytes();
                out.push(bytes.len() as u8);
                out.extend_from_slice(bytes);
            }
        }
        out
    }
}

fn push_triple(out: &mut Vec<u8>, a: u32, b: u32, c: u32) {
    out.extend_from_slice(&a.to_be_bytes());
    out.extend_from_slice(&b.to_be_bytes());
    out.extend_from_slice(&c.to_be_bytes());
}

fn encode_compact(tag: u8, val: u64, out: &mut Vec<u8>) {
    debug_assert!(tag < 7);
    if val < 16 {
        out.push(((val as u8) << 4) | tag);
    } else if val < 2048 {
        let b0 = (((val >> 3) as u8) & 0xE0) | 0x08 | tag;
        let b1 = (val & 0xFF) as u8;
        out.push(b0);
        out.push(b1);
    } else {
        let be = val.to_be_bytes();
        let first_nz = be.iter().position(|&b| b != 0).unwrap_or(7);
        let slice = &be[first_nz..];
        let count = slice.len();
        debug_assert!((2..=8).contains(&count));
        let b0 = (((count - 2) as u8) << 5) | 0x18 | tag;
        out.push(b0);
        out.extend_from_slice(slice);
    }
}

fn compute_deterministic_vsn(module: &Atom, exports: &[CompanionFnStub]) -> u128 {
    let mut hasher = Md5::new();
    hasher.update(module.as_str().as_bytes());
    hasher.update([0]);
    // Frame each name with its byte length: raw concatenation is
    // ambiguous because names may contain the `/` separator byte (e.g.
    // `a`/65 followed by `b`/66 hashes like the single export `a/Ab`/66).
    for e in exports {
        let name = e.name.as_str().as_bytes();
        let len = u64::try_from(name.len()).unwrap_or(u64::MAX);
        hasher.update(len.to_be_bytes());
        hasher.update(name);
        hasher.update([b'/', e.arity]);
    }
    let digest: [u8; 16] = hasher.finalize().into();
    u128::from_be_bytes(digest)
}

fn etf_u128(val: u128) -> Term {
    if let Ok(small) = u8::try_from(val) {
        Term::SmallInteger(small)
    } else if let Ok(int) = i32::try_from(val) {
        Term::Integer(int)
    } else {
        let le = val.to_le_bytes();
        let last_nz = le.iter().rposition(|&b| b != 0).unwrap_or(0);
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: le[..=last_nz].to_vec(),
        })
    }
}

fn etf_proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn etf_charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    etf_proper_list(elements)
}

fn make_attr_pair(key: Atom, values: Vec<Term>) -> Term {
    Term::Tuple(vec![Term::Atom(key), etf_proper_list(values)])
}

fn is_attr_key(entry: &Term, target: &str) -> bool {
    matches!(entry, Term::Tuple(fields) if matches!(fields.as_slice(), [Term::Atom(k), _] if k.as_str() == target))
}

fn decode_attr_proplist(term: &Term) -> Result<Vec<Term>, CompanionSynthError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => Ok(elements.clone()),
        other => Err(CompanionSynthError::InvalidAttributeChunk(format!(
            "expected proper list for Attr chunk, got {other:?}"
        ))),
    }
}
