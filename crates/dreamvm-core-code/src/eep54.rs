#![forbid(unsafe_code)]

//! Rust helpers for inspecting argument type mismatches and building EEP-54 metadata.
//!
//! [`diagnose_call_type_mismatch`] consults active module type metadata and
//! built-in OTP contracts on demand.

use core::fmt::Write as _;

use dreamvm_core_heap::binary::read_bits_be_u64;
use dreamvm_core_heap::flatmap::MAX_FLATMAP_ARITY;
use dreamvm_core_heap::region::{RegionOwner, compute_flatmap_flags, pack_bytes_le_into_slice};
use dreamvm_core_word::erly_bridge::{EXT_ID_KIND_PID, EXT_ID_KIND_PORT, EXT_ID_KIND_REF};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_CLOSURE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HeaderWord, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::CodeServer;
use crate::type_table::{IntBounds, NO_STRUCT_SHAPE, ParamTypeSummary, TypeTagBits};

/// Bounded summary of a runtime `RawWord` argument inspected on a cold exception path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActualValueInfo {
    pub tags: TypeTagBits,
    /// Inline integer value. Boxed integers are classified without reading their magnitude.
    pub int_val: Option<i64>,
    pub tuple_arity: Option<usize>,
    /// Complete key list for a flat map whose keys are all atoms.
    pub flatmap_keys: Option<Vec<u32>>,
    pub type_name: String,
    pub preview: String,
}

/// Single 1-based argument mismatch (`expected integer(), got binary() (<<"10">>)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgTypeMismatch {
    pub arg_index_1based: usize,
    pub expected_type: String,
    pub actual_type: String,
    pub actual_preview: String,
}

/// Optional enclosing caller frame metadata (`file`, `line`, and declared `-spec` / `@spec`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerFrameDiagnostic {
    pub mfa: String,
    pub location: Option<(String, u32)>,
    pub spec_text: Option<String>,
}

/// Structured cold-path EEP-54 diagnostic for a failed BIF or function call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eep54ExceptionDiagnostic {
    pub reason_headline: String,
    pub callee_mfa: String,
    pub called_as: String,
    pub mismatches: Vec<ArgTypeMismatch>,
    pub caller: Option<CallerFrameDiagnostic>,
}

impl Eep54ExceptionDiagnostic {
    /// Renders the human-readable EEP-54 exception diagnostic block.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "** exception error: {}", self.reason_headline);
        let _ = writeln!(out, "     in function  {}", self.callee_mfa);
        let _ = writeln!(out, "        called as {}", self.called_as);
        for m in &self.mismatches {
            let _ = writeln!(
                out,
                "        *** argument {}: expected {}, got {} ({})",
                m.arg_index_1based, m.expected_type, m.actual_type, m.actual_preview
            );
        }
        if let Some(caller) = &self.caller {
            match &caller.location {
                Some((file, line)) if *line > 0 => {
                    let _ = writeln!(
                        out,
                        "     in call from {} ({file}, line {line})",
                        caller.mfa
                    );
                }
                _ => {
                    let _ = writeln!(out, "     in call from {}", caller.mfa);
                }
            }
            if let Some(spec) = &caller.spec_text {
                let _ = writeln!(out, "        spec: {spec}");
            }
        }
        out
    }
}

/// Classifies `word` without mutating or walking unbounded heap structures.
#[must_use]
pub fn describe_actual_word(
    word: RawWord,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> ActualValueInfo {
    if let Some(n) = word.as_small() {
        return ActualValueInfo {
            tags: TypeTagBits::SMALL_I61,
            int_val: Some(n),
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "integer()".to_owned(),
            preview: n.to_string(),
        };
    }
    if let Some(aid) = word.as_atom() {
        let name = atoms.resolve(aid).unwrap_or_default();
        let is_bool = aid == ATOM_TRUE || aid == ATOM_FALSE;
        return ActualValueInfo {
            tags: if is_bool {
                TypeTagBits::BOOLEAN | TypeTagBits::ATOM
            } else {
                TypeTagBits::ATOM
            },
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: if is_bool {
                "boolean()".to_owned()
            } else {
                "atom()".to_owned()
            },
            preview: quote_atom_preview(&name),
        };
    }
    if word.is_nil() {
        return ActualValueInfo {
            tags: TypeTagBits::NIL,
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "[]".to_owned(),
            preview: "[]".to_owned(),
        };
    }
    if word == RawWord::EMPTY_TUPLE {
        return ActualValueInfo {
            tags: TypeTagBits::EMPTY_TUPLE,
            int_val: None,
            tuple_arity: Some(0),
            flatmap_keys: None,
            type_name: "{}".to_owned(),
            preview: "{}".to_owned(),
        };
    }
    if let Some(pid_txt) = dreamvm_core_heap::term_printer::local_pid_text(word) {
        return ActualValueInfo {
            tags: TypeTagBits::PID,
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "pid()".to_owned(),
            preview: pid_txt,
        };
    }
    if word.as_port().is_some() {
        return ActualValueInfo {
            tags: TypeTagBits::PORT_OR_REF,
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "port()".to_owned(),
            preview: "#Port<...>".to_owned(),
        };
    }
    match word.tag() {
        TAG_CONS => ActualValueInfo {
            tags: TypeTagBits::CONS,
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "nonempty_maybe_improper_list()".to_owned(),
            preview: "[...]".to_owned(),
        },
        TAG_TUPLE => {
            let info = heap
                .with_turn_read(word, |read, w| {
                    let arity = read.tuple_arity(w)?;
                    let first_atom = if arity >= 1 {
                        let sl = read.space_slice(w.raw().0);
                        sl.get(w.raw().ptr_index() + 1).and_then(|e| e.as_atom())
                    } else {
                        None
                    };
                    Some((arity, first_atom))
                })
                .flatten();
            let (arity, first_atom) = info.unwrap_or((0, None));
            let preview = if let Some(tag_aid) = first_atom
                && let Some(tag_str) = atoms.resolve(tag_aid)
            {
                if arity == 1 {
                    format!("{{{}}}", quote_atom_preview(&tag_str))
                } else {
                    format!("{{{}, ...}}/{arity}", quote_atom_preview(&tag_str))
                }
            } else {
                format!("{{...}}/{arity}")
            };
            ActualValueInfo {
                tags: if arity == 0 {
                    TypeTagBits::EMPTY_TUPLE
                } else {
                    TypeTagBits::TUPLE
                },
                int_val: None,
                tuple_arity: Some(arity),
                flatmap_keys: None,
                type_name: "tuple()".to_owned(),
                preview,
            }
        }
        TAG_BOXED => {
            let inspected = heap
                .with_turn_read(word, |read, w| {
                    let sl = read.space_slice(w.raw().0);
                    let idx = w.raw().ptr_index();
                    let hdr = sl.get(idx)?.0;
                    let sub = hdr & HDR_SUBTAG_MASK;
                    if sub == HDR_FLOAT {
                        let bits = sl.get(idx + 1)?.0;
                        let fv = f64::from_bits(bits);
                        return Some((
                            TypeTagBits::FINITE_FLOAT,
                            "float()".to_owned(),
                            format!("{fv:?}"),
                            None,
                        ));
                    }
                    if sub == HDR_BIG_INT {
                        return Some((
                            TypeTagBits::BIG_INT,
                            "integer()".to_owned(),
                            "#Integer<...>".to_owned(),
                            None,
                        ));
                    }
                    if sub == HDR_FLATMAP {
                        let sz = RawWord::header_payload(hdr);
                        let keys = if sz == 0 {
                            Some(Vec::new())
                        } else if sz <= MAX_FLATMAP_ARITY {
                            let kt = *sl.get(idx + 1)?;
                            let start = kt.ptr_index() + 1;
                            read.space_slice(kt.0)
                                .get(start..start + sz)?
                                .iter()
                                .map(|key| key.as_atom())
                                .collect()
                        } else {
                            None
                        };
                        return Some((
                            TypeTagBits::FLAT_MAP,
                            "map()".to_owned(),
                            format!("#{{...}}/{sz}"),
                            keys,
                        ));
                    }
                    if sub == HDR_HAMT_NODE {
                        return Some((
                            TypeTagBits::MAP,
                            "map()".to_owned(),
                            "#{...}".to_owned(),
                            None,
                        ));
                    }
                    if sub == HDR_HEAP_BIN || sub == HDR_REFC_BIN || sub == HDR_SUB_BIN {
                        let (byte_len, tail_bits) = if sub == HDR_SUB_BIN {
                            let (tail_bits, _) = RawWord::sub_bin_rem_bits(hdr);
                            (sl.get(idx + 3)?.0 as usize, tail_bits)
                        } else {
                            (RawWord::header_payload(hdr), 0)
                        };
                        if tail_bits != 0 {
                            let bit_len = byte_len
                                .saturating_mul(8)
                                .saturating_add(usize::from(tail_bits));
                            return Some((
                                TypeTagBits::BITSTRING,
                                "bitstring()".to_owned(),
                                format!("<<...:{bit_len}>>"),
                                None,
                            ));
                        }
                        let mut preview_bytes = [0; 32];
                        let take = byte_len.min(preview_bytes.len());
                        for (i, byte) in preview_bytes[..take].iter_mut().enumerate() {
                            *byte = read_bits_be_u64(read, w, i * 8, 8)? as u8;
                        }
                        let preview =
                            format_binary_preview(&preview_bytes[..take], byte_len > take);
                        return Some((TypeTagBits::BINARY, "binary()".to_owned(), preview, None));
                    }
                    if hdr == HDR_MATCH_CTX {
                        return Some((
                            TypeTagBits::BITSTRING,
                            "bitstring()".to_owned(),
                            "<<...>>".to_owned(),
                            None,
                        ));
                    }
                    if sub == HDR_CLOSURE {
                        return Some((
                            TypeTagBits::FUN,
                            "fun()".to_owned(),
                            "#Fun<...>".to_owned(),
                            None,
                        ));
                    }
                    if sub == HDR_LOCAL_REF {
                        return Some((
                            TypeTagBits::PORT_OR_REF,
                            "reference()".to_owned(),
                            "#Ref<...>".to_owned(),
                            None,
                        ));
                    }
                    if sub == HDR_EXTERNAL_ID {
                        let (tag, name, preview) = match HeaderWord(hdr).flags() & 0b11 {
                            EXT_ID_KIND_PID => (TypeTagBits::PID, "pid()", "<...>"),
                            EXT_ID_KIND_PORT => (TypeTagBits::PORT_OR_REF, "port()", "#Port<...>"),
                            EXT_ID_KIND_REF => {
                                (TypeTagBits::PORT_OR_REF, "reference()", "#Ref<...>")
                            }
                            _ => return None,
                        };
                        return Some((tag, name.to_owned(), preview.to_owned(), None));
                    }
                    None
                })
                .flatten();
            if let Some((tags, type_name, preview, flatmap_keys)) = inspected {
                ActualValueInfo {
                    tags,
                    int_val: None,
                    tuple_arity: None,
                    flatmap_keys,
                    type_name,
                    preview,
                }
            } else {
                ActualValueInfo {
                    tags: TypeTagBits::ANY,
                    int_val: None,
                    tuple_arity: None,
                    flatmap_keys: None,
                    type_name: "term()".to_owned(),
                    preview: "#Term<...>".to_owned(),
                }
            }
        }
        _ => ActualValueInfo {
            tags: TypeTagBits::ANY,
            int_val: None,
            tuple_arity: None,
            flatmap_keys: None,
            type_name: "term()".to_owned(),
            preview: "#Term<...>".to_owned(),
        },
    }
}

/// Diagnoses expected-vs-actual argument type mismatches on a cold exception path.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn diagnose_call_type_mismatch(
    reason_atom_name: &str,
    callee_mod_atom: u32,
    callee_fun_atom: u32,
    args: &[RawWord],
    caller_site: Option<(u32, u32)>,
    code_server: Option<&CodeServer>,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> Option<Eep54ExceptionDiagnostic> {
    let arity_u8 = u8::try_from(args.len()).ok()?;
    let mod_name = atoms
        .resolve(callee_mod_atom)
        .unwrap_or_else(|| "<unknown>".to_owned());
    let fun_name = atoms
        .resolve(callee_fun_atom)
        .unwrap_or_else(|| "<unknown>".to_owned());
    let actuals: Vec<ActualValueInfo> = args
        .iter()
        .map(|&w| describe_actual_word(w, heap, atoms))
        .collect();
    let mut mismatches: Vec<ArgTypeMismatch> = Vec::new();

    let callee_mod_opt = code_server.and_then(|cs| cs.get_active(callee_mod_atom));
    if let Some(cm) = callee_mod_opt {
        let cm_tt = cm.type_table.get_with_atoms(atoms);
        if let Some(fn_sum) = cm_tt.find_function(callee_fun_atom, arity_u8) {
            let params = cm_tt.params_of(fn_sum);
            for (i, (param, actual)) in params.iter().zip(actuals.iter()).enumerate() {
                if !value_satisfies_param(actual, param, Some(cm_tt)) {
                    mismatches.push(ArgTypeMismatch {
                        arg_index_1based: i + 1,
                        expected_type: cm_tt
                            .arg_type_string(fn_sum, i)
                            .map(str::to_owned)
                            .unwrap_or_else(|| param.expected_type_label()),
                        actual_type: actual.type_name.clone(),
                        actual_preview: actual.preview.clone(),
                    });
                }
            }
        }
    }

    if mismatches.is_empty()
        && let Some(builtin_params) =
            builtin_otp_bif_signature(&mod_name, &fun_name, arity_u8, &actuals)
    {
        for (i, ((param, label), actual)) in builtin_params.iter().zip(actuals.iter()).enumerate() {
            if !value_satisfies_param(actual, param, None) {
                mismatches.push(ArgTypeMismatch {
                    arg_index_1based: i + 1,
                    expected_type: (*label).to_owned(),
                    actual_type: actual.type_name.clone(),
                    actual_preview: actual.preview.clone(),
                });
            }
        }
    }

    if mismatches.is_empty() {
        return None;
    }
    let callee_mfa = format!("{mod_name}:{fun_name}/{arity_u8}");
    let called_args: Vec<&str> = actuals.iter().map(|a| a.preview.as_str()).collect();
    let called_as = format!("{mod_name}:{fun_name}({})", called_args.join(", "));

    let caller = caller_site.and_then(|(caller_mod_id, caller_pc)| {
        let cs = code_server?;
        let caller_mod = cs.get_by_id(caller_mod_id)?;
        let caller_mod_name = atoms
            .resolve(caller_mod.name_atom)
            .or_else(|| caller_mod.type_table.module_name_str().map(str::to_owned))?;
        let fd = caller_mod.function_containing_pc(caller_pc)?;
        let caller_fun_name = atoms.resolve(fd.fun_atom)?;
        let mfa = format!("{caller_mod_name}:{caller_fun_name}/{}", fd.arity);
        let location = caller_mod
            .location_at_pc(caller_pc, fd.func_info_pc)
            .map(|(f, l)| (f.to_owned(), l));
        let spec_text = caller_mod
            .type_table
            .find_function(fd.fun_atom, fd.arity)
            .and_then(|fs| caller_mod.type_table.spec_text_for(fs))
            .map(str::to_owned);
        Some(CallerFrameDiagnostic {
            mfa,
            location,
            spec_text,
        })
    });

    let reason_headline = match reason_atom_name {
        "badarg" => "bad argument".to_owned(),
        "function_clause" => "no function clause matching".to_owned(),
        "badarith" => "an error occurred when evaluating an arithmetic expression".to_owned(),
        other => other.to_owned(),
    };

    Some(Eep54ExceptionDiagnostic {
        reason_headline,
        callee_mfa,
        called_as,
        mismatches,
        caller,
    })
}

/// Builds an EEP-54 metadata map with binary messages keyed by argument position.
///
/// An embedding that passes this map to OTP's formatter must supply
/// `dreamvm_error_info:format_error/2`. Positions must be unique and in
/// 1..=255, and the cause map must fit in one flat map.
pub fn materialize_eep54_error_info_map(
    diag: &Eep54ExceptionDiagnostic,
    heap: &mut RegionOwner,
    atoms: &AtomTable,
) -> Option<RawWord> {
    if diag.mismatches.is_empty() || diag.mismatches.len() > MAX_FLATMAP_ARITY {
        return None;
    }
    let mut seen = [false; crate::MAX_ARG + 1];
    for mismatch in &diag.mismatches {
        let pos = mismatch.arg_index_1based;
        if pos == 0 || core::mem::replace(seen.get_mut(pos)?, true) {
            return None;
        }
    }
    let mut cause_entries: Vec<(RawWord, RawWord)> = Vec::with_capacity(diag.mismatches.len());
    for m in &diag.mismatches {
        let msg = format!(
            "expected {}, got {} ({})",
            m.expected_type, m.actual_type, m.actual_preview
        );
        let bin_w = alloc_young_heap_binary(heap, msg.as_bytes());
        cause_entries.push((RawWord::small(m.arg_index_1based as i64), bin_w));
    }
    let cause_map = alloc_young_flatmap(heap, &mut cause_entries);

    let k_module = RawWord::atom(atoms.intern("module"));
    let v_module = RawWord::atom(atoms.intern("dreamvm_error_info"));
    let k_function = RawWord::atom(atoms.intern("function"));
    let v_function = RawWord::atom(atoms.intern("format_error"));
    let k_cause = RawWord::atom(atoms.intern("cause"));

    let mut top_entries = [
        (k_module, v_module),
        (k_function, v_function),
        (k_cause, cause_map),
    ];
    Some(alloc_young_flatmap(heap, &mut top_entries))
}

fn alloc_young_heap_binary(heap: &mut RegionOwner, bytes: &[u8]) -> RawWord {
    let data_words = bytes.len().div_ceil(8);
    let need = 1 + data_words;
    let idx = heap.alloc_young(need);
    heap.young[idx] = RawWord::heap_bin_header(bytes.len());
    pack_bytes_le_into_slice(&mut heap.young[idx + 1..idx + 1 + data_words], bytes);
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
}

fn alloc_young_flatmap(heap: &mut RegionOwner, entries: &mut [(RawWord, RawWord)]) -> RawWord {
    debug_assert!(!entries.is_empty() && entries.len() <= MAX_FLATMAP_ARITY);
    debug_assert!(
        entries
            .iter()
            .all(|(key, _)| key.is_atom() || key.as_small().is_some())
    );
    entries.sort_unstable_by(|(a, _), (b, _)| a.immediate_key_cmp(*b));
    let n = entries.len();
    let kt_words = 1 + n;
    let map_words = 2 + n;
    let need = kt_words + map_words;
    let kt_idx = heap.alloc_young(need);
    heap.young[kt_idx] = RawWord::tuple_header(n);
    for (i, &(k, _)) in entries.iter().enumerate() {
        heap.young[kt_idx + 1 + i] = k;
    }
    let flags = compute_flatmap_flags(&heap.young[kt_idx + 1..kt_idx + kt_words]);
    let kt_word = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, kt_idx);
    let map_idx = kt_idx + kt_words;
    heap.young[map_idx] = RawWord::flatmap_header(n, flags);
    heap.young[map_idx + 1] = kt_word;
    for (i, &(_, v)) in entries.iter().enumerate() {
        heap.young[map_idx + 2 + i] = v;
    }
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, map_idx)
}

fn value_satisfies_param(
    actual: &ActualValueInfo,
    param: &ParamTypeSummary,
    table: Option<&crate::type_table::ModuleTypeTable>,
) -> bool {
    if param.tags.is_any() || !param.tags.is_known() {
        return true;
    }
    if actual.tags == TypeTagBits::ANY {
        return true;
    }
    if (actual.tags.0 & param.tags.0) == 0 {
        // Boolean values satisfy ATOM, and Binary satisfies BITSTRING.
        let bool_as_atom =
            actual.tags.contains(TypeTagBits::BOOLEAN) && param.tags.contains(TypeTagBits::ATOM);
        let bin_as_bits = actual.tags.contains(TypeTagBits::BINARY)
            && param.tags.contains(TypeTagBits::BITSTRING);
        let flat_as_map =
            actual.tags.contains(TypeTagBits::FLAT_MAP) && param.tags.contains(TypeTagBits::MAP);
        if !bool_as_atom && !bin_as_bits && !flat_as_map {
            return false;
        }
    }
    if let Some(iv) = actual.int_val
        && actual.tags.is_integer()
        && param.tags.is_integer()
        && !param.tags.contains(TypeTagBits::FINITE_FLOAT)
        && !param.bounds.contains_i64(iv)
    {
        return false;
    }
    if let Some(ar) = actual.tuple_arity
        && (param.tags == TypeTagBits::TUPLE
            || param.tags == (TypeTagBits::TUPLE | TypeTagBits::EMPTY_TUPLE))
    {
        if param.exact_tuple_arity && ar != usize::from(param.min_tuple_arity) {
            return false;
        }
        if ar < usize::from(param.min_tuple_arity) {
            return false;
        }
    }
    if param.struct_shape_idx != NO_STRUCT_SHAPE
        && let Some(tbl) = table
        && let Some(shape) = tbl.struct_shapes.get(param.struct_shape_idx as usize)
        && actual.tags == TypeTagBits::FLAT_MAP
    {
        return actual.flatmap_keys.as_ref().is_some_and(|keys| {
            keys.len() == shape.sorted_key_atoms.len()
                && shape
                    .sorted_key_atoms
                    .iter()
                    .all(|atom| keys.contains(atom))
        });
    }
    true
}

fn builtin_otp_bif_signature(
    module: &str,
    fun: &str,
    arity: u8,
    actuals: &[ActualValueInfo],
) -> Option<Vec<(ParamTypeSummary, &'static str)>> {
    let p_int = (
        ParamTypeSummary::from_tags(TypeTagBits::INTEGER),
        "integer()",
    );
    let p_pos_int = (
        ParamTypeSummary::with_bounds(TypeTagBits::INTEGER, IntBounds::at_least(1)),
        "pos_integer()",
    );
    let p_nonneg_int = (
        ParamTypeSummary::with_bounds(TypeTagBits::INTEGER, IntBounds::at_least(0)),
        "non_neg_integer()",
    );
    let p_bin = (ParamTypeSummary::from_tags(TypeTagBits::BINARY), "binary()");
    let p_bits = (
        ParamTypeSummary::from_tags(TypeTagBits::BINARY | TypeTagBits::BITSTRING),
        "bitstring()",
    );
    let p_map = (
        ParamTypeSummary::from_tags(TypeTagBits::FLAT_MAP | TypeTagBits::MAP),
        "map()",
    );
    let p_list = (ParamTypeSummary::from_tags(TypeTagBits::LIST), "list()");
    let p_cons = (
        ParamTypeSummary::from_tags(TypeTagBits::CONS),
        "nonempty_list()",
    );
    let p_any = (ParamTypeSummary::any(), "term()");
    let p_atom = (
        ParamTypeSummary::from_tags(TypeTagBits::ATOM | TypeTagBits::BOOLEAN),
        "atom()",
    );

    match (module, fun, arity) {
        ("lists", "seq", 2) => Some(vec![p_int, p_int]),
        ("lists", "seq", 3) => Some(vec![p_int, p_int, p_int]),
        ("lists", "reverse", 1) => Some(vec![p_list]),
        ("lists", "reverse", 2) => Some(vec![p_list, p_any]),
        ("erlang", "hd", 1) => Some(vec![p_cons]),
        ("erlang", "tl", 1) => Some(vec![p_cons]),
        ("erlang", "length", 1) => Some(vec![p_list]),
        ("erlang", "byte_size", 1) | ("erlang", "bit_size", 1) => Some(vec![p_bits]),
        ("erlang", "tuple_size", 1) => Some(vec![(
            ParamTypeSummary::from_tags(TypeTagBits::TUPLE | TypeTagBits::EMPTY_TUPLE),
            "tuple()",
        )]),
        ("erlang", "element", 2) => {
            let max_idx = actuals.get(1).and_then(|a| a.tuple_arity);
            let idx_param = match max_idx {
                Some(ar) if ar >= 1 => (
                    ParamTypeSummary::with_bounds(
                        TypeTagBits::INTEGER,
                        IntBounds::bounded(1, ar as i64),
                    ),
                    "pos_integer() within tuple arity",
                ),
                _ => p_pos_int,
            };
            let mut tup = ParamTypeSummary::from_tags(TypeTagBits::TUPLE);
            tup.min_tuple_arity = 1;
            Some(vec![idx_param, (tup, "nonempty_tuple()")])
        }
        ("erlang", "map_size", 1) => Some(vec![p_map]),
        ("maps", "get", 2)
        | ("maps", "find", 2)
        | ("maps", "is_key", 2)
        | ("maps", "remove", 2) => Some(vec![p_any, p_map]),
        ("maps", "get", 3) => Some(vec![p_any, p_map, p_any]),
        ("maps", "put", 3) | ("maps", "update", 3) => Some(vec![p_any, p_any, p_map]),
        ("erlang", "binary_part", 2) => {
            let mut tup2 = ParamTypeSummary::from_tags(TypeTagBits::TUPLE);
            tup2.min_tuple_arity = 2;
            tup2.exact_tuple_arity = true;
            Some(vec![p_bin, (tup2, "{non_neg_integer(), integer()}")])
        }
        ("erlang", "binary_part", 3) => Some(vec![p_bin, p_nonneg_int, p_int]),
        ("erlang", "binary_to_integer", 1) => Some(vec![p_bin]),
        ("erlang", "integer_to_binary", 1) => Some(vec![p_int]),
        ("erlang", "atom_to_binary", 1) => Some(vec![p_atom]),
        _ => None,
    }
}

fn quote_atom_preview(text: &str) -> String {
    let mut chars = text.chars();
    let bare = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
    if bare {
        text.to_owned()
    } else {
        let mut escaped = String::from("'");
        for c in text.chars() {
            match c {
                '\'' => escaped.push_str("\\'"),
                '\\' => escaped.push_str("\\\\"),
                '\n' => escaped.push_str("\\n"),
                '\t' => escaped.push_str("\\t"),
                '\r' => escaped.push_str("\\r"),
                c if c.is_control() => {
                    let _ = write!(escaped, "\\{:03o}", u32::from(c));
                }
                c => escaped.push(c),
            }
        }
        escaped.push('\'');
        escaped
    }
}

fn format_binary_preview(slice: &[u8], truncated: bool) -> String {
    if let Ok(s) = core::str::from_utf8(slice)
        && s.chars().all(|c| !c.is_control())
    {
        let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
        if truncated {
            format!("<<\"{escaped}\"...>>")
        } else {
            format!("<<\"{escaped}\">>")
        }
    } else {
        let mut parts = Vec::with_capacity(slice.len().min(8));
        for &b in slice.iter().take(8) {
            parts.push(b.to_string());
        }
        if truncated || slice.len() > 8 {
            format!("<<{}, ...>>", parts.join(","))
        } else {
            format!("<<{}>>", parts.join(","))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw};
    use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;

    #[test]
    fn maps_get_with_default_reports_the_map_argument() {
        let atoms = AtomTable::new();
        let heap = RegionOwner::with_capacity(0, 0);
        let diag = diagnose_call_type_mismatch(
            "badmap",
            atoms.intern("maps"),
            atoms.intern("get"),
            &[RawWord::nil(), RawWord::small(1), RawWord::small(2)],
            None,
            None,
            &heap,
            &atoms,
        )
        .unwrap();
        assert_eq!(diag.mismatches.len(), 1);
        assert_eq!(diag.mismatches[0].arg_index_1based, 2);
    }

    #[test]
    fn shifted_whole_byte_window_has_a_bounded_binary_preview() {
        let mut heap = RegionOwner::with_capacity(128, 0);
        let (word, overflow) = heap
            .with_heap_mut(|heap| {
                let root = alloc_binary_raw(heap, &[0x20; 34]);
                alloc_sub_bin_raw(heap, 0, 1, root, 0, 33).unwrap()
            })
            .unwrap();
        assert!(overflow.is_none());
        let actual = describe_actual_word(word, &heap, &AtomTable::new());
        assert_eq!(actual.tags, TypeTagBits::BINARY);
        assert_eq!(actual.preview, format!("<<\"{}\"...>>", "@".repeat(32)));
    }

    #[test]
    fn struct_shape_uses_the_complete_atom_key_set() {
        use crate::type_table::{ModuleTypeTable, NO_ROOT_LIT_IDX, StructShapeHint};

        let atoms = AtomTable::new();
        let z = atoms.intern("z");
        let a = atoms.intern("a");
        let mut heap = RegionOwner::with_capacity(128, 0);
        let ((atom_map, mixed_map), overflow) = heap
            .with_heap_mut(|heap| {
                let mut pairs = [(RawWord::atom(z), RawWord::nil()); 3];
                pairs[1].0 = RawWord::atom(a);
                pairs[2].0 = RawWord::small(2);
                (
                    alloc_flatmap_pairs_raw(heap, &pairs[..2]).unwrap(),
                    alloc_flatmap_pairs_raw(heap, &pairs).unwrap(),
                )
            })
            .unwrap();
        assert!(overflow.is_none());
        let mut table = ModuleTypeTable::empty();
        table.struct_shapes = Box::new_in(
            [StructShapeHint {
                name_atom: 0,
                sorted_key_atoms: crate::alloc_code_slice(&[a, z]),
                root_lit_idx: NO_ROOT_LIT_IDX,
            }],
            dreamvm_core_heap::OriginAlloc::new(),
        );
        let mut param = ParamTypeSummary::from_tags(TypeTagBits::FLAT_MAP);
        param.struct_shape_idx = 0;
        assert!(value_satisfies_param(
            &describe_actual_word(atom_map, &heap, &atoms),
            &param,
            Some(&table)
        ));
        assert!(!value_satisfies_param(
            &describe_actual_word(mixed_map, &heap, &atoms),
            &param,
            Some(&table)
        ));
    }

    #[test]
    fn rejects_duplicate_diagnostic_argument_positions() {
        let mut heap = RegionOwner::with_capacity(0, 0);
        let atoms = AtomTable::new();
        let mismatch = ArgTypeMismatch {
            arg_index_1based: 1,
            expected_type: "map()".into(),
            actual_type: "integer()".into(),
            actual_preview: "42".into(),
        };
        let diag = Eep54ExceptionDiagnostic {
            reason_headline: String::new(),
            callee_mfa: String::new(),
            called_as: String::new(),
            mismatches: vec![mismatch.clone(), mismatch],
            caller: None,
        };
        assert!(materialize_eep54_error_info_map(&diag, &mut heap, &atoms).is_none());
    }

    #[test]
    fn atom_preview_escapes_terminal_controls() {
        assert_eq!(quote_atom_preview("x\ny\u{1b}"), "'x\\ny\\033'");
    }

    #[test]
    fn external_identities_keep_their_kind_in_argument_diagnostics() {
        use dreamvm_core_word::HeaderSubtag;

        let atoms = AtomTable::new();
        let mut heap = RegionOwner::with_capacity(2, 0);
        let idx = heap.alloc_young(2);
        let word = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        for (kind, tags, name) in [
            (EXT_ID_KIND_PID, TypeTagBits::PID, "pid()"),
            (EXT_ID_KIND_PORT, TypeTagBits::PORT_OR_REF, "port()"),
            (EXT_ID_KIND_REF, TypeTagBits::PORT_OR_REF, "reference()"),
        ] {
            heap.young[idx] = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, kind, 0).0);
            let actual = describe_actual_word(word, &heap, &atoms);
            assert_eq!(actual.tags, tags);
            assert_eq!(actual.type_name, name);
        }
    }
}
