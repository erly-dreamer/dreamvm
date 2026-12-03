//! `erlang:process_display(Pid, backtrace)` stack dumps (`process_display` and
//! `erts_stack_dump`, `erts/emulator/beam/erl_bif_info.c` / `erl_process.c`).
//!
//! OTP leaves the format "not further defined". DREAM follows its layout: the
//! current program counter, then one block per saved call frame with its return
//! address and saved `y` registers, ending at `<terminate process normally>`.
//! Addresses are instruction indices. Immediate terms print exactly; compound
//! terms print as their shape (`{...}/3`, `[...]`, `<<...>>`), because the dump
//! must not allocate on, or walk unbounded structure of, the process it describes.
//! Quoted atom previews use `term_printer`'s escape sequences; a name the atom
//! table cannot resolve prints as `''`, and a saved-word block whose base
//! precedes the previous block's end clamps to it silently.

use std::fmt::Write as _;

use dreamvm_core_code::{
    CallFrame, CodeModule, CodeServer, Eep54ExceptionDiagnostic,
    eep54::{diagnose_call_type_mismatch, materialize_eep54_error_info_map},
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{AtomTable, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE};

/// The live stack a dump describes.
pub struct StackView<'a> {
    pub module: &'a CodeModule,
    pub pc: u32,
    pub call_frames: &'a [CallFrame],
    pub saved_words: &'a [RawWord],
}

/// Cold-path snapshot of an uncaught or diagnostic-formatted exception (`ColdActorState` / EEP-54).
pub struct ColdExceptionView<'a> {
    pub reason_atom: &'a str,
    pub callee_mod_atom: u32,
    pub callee_fun_atom: u32,
    pub live_args: &'a [RawWord],
    pub stack: &'a StackView<'a>,
}

/// Evaluates zero-hot-cost EEP-54 expected-vs-actual argument type diagnostics for `exc`,
/// linking the failing callee signature (`CodeModule::type_table` or OTP BIF contract) with the
/// immediate caller frame's source file, line number, and `-spec` / `@spec`.
#[must_use]
pub fn diagnose_cold_exception(
    exc: &ColdExceptionView<'_>,
    code_server: Option<&CodeServer>,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> Option<Eep54ExceptionDiagnostic> {
    let caller_site = exc
        .stack
        .call_frames
        .last()
        .map(|f| (f.caller_mod_id, f.ret_pc.saturating_sub(1)));
    diagnose_call_type_mismatch(
        exc.reason_atom,
        exc.callee_mod_atom,
        exc.callee_fun_atom,
        exc.live_args,
        caller_site,
        code_server,
        heap,
        atoms,
    )
}

/// Renders the multi-line EEP-54 expected-vs-actual exception report on the cold error path.
#[must_use]
pub fn render_eep54_exception(
    exc: &ColdExceptionView<'_>,
    code_server: Option<&CodeServer>,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> Option<String> {
    diagnose_cold_exception(exc, code_server, heap, atoms).map(|d| d.render())
}

/// Materializes an EEP-54 `error_info` `FlatMap` (`#{module => dreamvm_error_info, ...}`) on
/// `heap` for cold exception stacktrace tuples.
pub fn build_cold_eep54_error_info_map(
    exc: &ColdExceptionView<'_>,
    code_server: Option<&CodeServer>,
    heap: &mut RegionOwner,
    atoms: &AtomTable,
) -> Option<RawWord> {
    let diag = diagnose_cold_exception(exc, code_server, heap, atoms)?;
    materialize_eep54_error_info_map(&diag, heap, atoms)
}

/// Renders the dump that `process_display/2` writes to standard error.
pub fn render_backtrace(
    stack: &StackView<'_>,
    code_server: Option<&CodeServer>,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Program counter: {:#018x} ({})",
        stack.pc,
        location(stack.module, stack.pc, atoms)
    );
    let mut frame_end = stack.saved_words.len();
    for (depth, frame) in stack.call_frames.iter().rev().enumerate() {
        let base = (frame.saved_base as usize).min(frame_end);
        for (y, &word) in stack.saved_words[base..frame_end].iter().rev().enumerate() {
            let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
        }
        frame_end = base;
        let caller = code_server
            .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
            .map_or_else(
                || "<unknown module>".to_owned(),
                |m| location(m, frame.ret_pc, atoms),
            );
        let _ = writeln!(
            out,
            "\n{depth:#018x} Return addr {:#018x} ({caller})",
            frame.ret_pc
        );
    }
    for (y, &word) in stack.saved_words[..frame_end].iter().rev().enumerate() {
        let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
    }
    let _ = writeln!(
        out,
        "\n{:#018x} Return addr {:#018x} (<terminate process normally>)",
        stack.call_frames.len(),
        0
    );
    out
}

/// Renders a unified process backtrace spanning the active frame (if BEAM) and any
/// parked cross-language activations on `ColdSuspendedState::caller_frames`.
pub fn render_backtrace_with_caller_frames(
    top: Option<&StackView<'_>>,
    caller_frames: &[dreamvm_core_actor::ParkedActivation],
    code_server: Option<&CodeServer>,
    heap: &RegionOwner,
    atoms: &AtomTable,
) -> String {
    if caller_frames.is_empty()
        && let Some(stack) = top
    {
        return render_backtrace(stack, code_server, heap, atoms);
    }
    let mut out = String::new();
    let mut depth = 0usize;
    let name = |a: u32| quote_atom(&atoms.resolve(a).unwrap_or_default());
    if let Some(stack) = top {
        let _ = writeln!(
            out,
            "Program counter: {:#018x} ({})",
            stack.pc,
            location(stack.module, stack.pc, atoms)
        );
        let mut frame_end = stack.saved_words.len();
        for frame in stack.call_frames.iter().rev() {
            let base = (frame.saved_base as usize).min(frame_end);
            for (y, &word) in stack.saved_words[base..frame_end].iter().rev().enumerate() {
                let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
            }
            frame_end = base;
            let caller = code_server
                .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
                .map_or_else(
                    || "<unknown module>".to_owned(),
                    |m| location(m, frame.ret_pc, atoms),
                );
            let _ = writeln!(
                out,
                "\n{depth:#018x} Return addr {:#018x} ({caller})",
                frame.ret_pc
            );
            depth += 1;
        }
        for (y, &word) in stack.saved_words[..frame_end].iter().rev().enumerate() {
            let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
        }
    } else if let Some(dreamvm_core_actor::ParkedActivation::Beam(b)) = caller_frames.last() {
        let (m, f, a) = b.call_site.callee_mfa;
        let _ = writeln!(
            out,
            "Program counter: {:#018x} ({}:{}/{a})",
            0,
            name(m),
            name(f)
        );
    } else {
        let _ = writeln!(out, "Program counter: {:#018x} (<native>)", 0);
    }

    for act in caller_frames.iter().rev() {
        match act {
            dreamvm_core_actor::ParkedActivation::Native(n) => {
                let (m, f, a) = n.mfa;
                let _ = writeln!(
                    out,
                    "\n{depth:#018x} Return addr {:#018x} ([native] {}:{}/{a})",
                    0,
                    name(m),
                    name(f)
                );
                depth += 1;
            }
            dreamvm_core_actor::ParkedActivation::Beam(b) => {
                let outer_mod = code_server
                    .and_then(|cs| cs.get_by_id(b.beam.active_mod_id))
                    .unwrap_or(&b.beam.module);
                if let dreamvm_core_actor::CallSiteCompletion::NextInsn { ret_pc } =
                    b.call_site.completion
                {
                    let cm = code_server
                        .and_then(|cs| cs.get_by_id(b.call_site.caller_mod_id))
                        .unwrap_or(outer_mod);
                    let _ = writeln!(
                        out,
                        "\n{depth:#018x} Return addr {:#018x} ({})",
                        ret_pc,
                        location(cm, ret_pc, atoms)
                    );
                    depth += 1;
                }
                let mut frame_end = b.beam.saved_words.len();
                for frame in b.beam.call_frames.iter().rev() {
                    let base = (frame.saved_base as usize).min(frame_end);
                    for (y, &word) in b.beam.saved_words[base..frame_end].iter().rev().enumerate() {
                        let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
                    }
                    frame_end = base;
                    let caller = code_server
                        .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
                        .or_else(|| {
                            (frame.caller_mod_id == b.beam.active_mod_id).then_some(outer_mod)
                        })
                        .map_or_else(
                            || "<unknown module>".to_owned(),
                            |m| location(m, frame.ret_pc, atoms),
                        );
                    let _ = writeln!(
                        out,
                        "\n{depth:#018x} Return addr {:#018x} ({caller})",
                        frame.ret_pc
                    );
                    depth += 1;
                }
                for (y, &word) in b.beam.saved_words[..frame_end].iter().rev().enumerate() {
                    let _ = writeln!(out, "y({y})     {}", render_word(heap, atoms, word));
                }
            }
        }
    }
    let _ = writeln!(
        out,
        "\n{depth:#018x} Return addr {:#018x} (<terminate process normally>)",
        0
    );
    out
}

fn location(module: &CodeModule, pc: u32, atoms: &AtomTable) -> String {
    let name = |a: u32| quote_atom(&atoms.resolve(a).unwrap_or_default());
    match module.function_containing_pc(pc) {
        Some(f) => format!(
            "{}:{}/{} + {}",
            name(module.name_atom),
            name(f.fun_atom),
            f.arity,
            pc.saturating_sub(f.func_info_pc)
        ),
        None => format!("{}:<unknown> + {pc}", name(module.name_atom)),
    }
}

fn render_word(heap: &RegionOwner, atoms: &AtomTable, word: RawWord) -> String {
    if let Some(n) = word.as_small() {
        return n.to_string();
    }
    if let Some(a) = word.as_atom() {
        let text = atoms.resolve(a).unwrap_or_default();
        return quote_atom(&text);
    }
    if word.is_nil() {
        return "[]".to_owned();
    }
    if let Some(text) = dreamvm_core_heap::term_printer::local_pid_text(word) {
        return text;
    }
    if word.as_port().is_some() {
        return "#Port<...>".to_owned();
    }
    match word.tag() {
        TAG_CONS => "[...]".to_owned(),
        TAG_TUPLE => {
            let arity = heap
                .with_turn_read(word, |read, w| read.tuple_arity(w))
                .flatten();
            arity.map_or_else(|| "{...}".to_owned(), |n| format!("{{...}}/{n}"))
        }
        TAG_BOXED => {
            let subtag = heap
                .with_turn_read(word, |read, _| {
                    read.space_slice(word.0)
                        .get(word.ptr_index())
                        .map(|h| h.0 & HDR_SUBTAG_MASK)
                })
                .flatten();
            boxed_shape(subtag).to_owned()
        }
        _ => "#Term<...>".to_owned(),
    }
}

fn boxed_shape(subtag: Option<u64>) -> &'static str {
    use dreamvm_core_word::{
        HDR_BIG_INT, HDR_CLOSURE, HDR_EXTERNAL_ID, HDR_FLOAT, HDR_HEAP_BIN, HDR_LOCAL_REF,
        HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN,
    };
    match subtag {
        Some(HDR_BIG_INT) => "#Integer<...>",
        Some(HDR_FLOAT) => "#Float<...>",
        Some(HDR_CLOSURE) => "#Fun<...>",
        Some(HDR_LOCAL_REF) => "#Ref<...>",
        Some(HDR_EXTERNAL_ID) => "#ExternalId<...>",
        Some(HDR_HEAP_BIN) | Some(HDR_SUB_BIN) | Some(HDR_REFC_BIN) => "<<...>>",
        Some(HDR_MATCH_CTX) => "#MatchCtx<...>",
        _ => "#Term<...>",
    }
}

fn quote_atom(text: &str) -> String {
    let mut chars = text.chars();
    let bare = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
    if bare {
        return text.to_owned();
    }
    // The same escape sequences `term_printer::quoted_atom` uses, so a
    // diagnostic dump never emits raw control bytes.
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            c if u32::from(c) < 32 || (128..160).contains(&u32::from(c)) => {
                let _ = write!(out, "\\{:03o}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod eep54_tests {
    use super::*;
    use dreamvm_core_code::CALL_FRAME_BEAM_MARKER;
    use dreamvm_core_code::beam_loader::load_beam_module;
    use dreamvm_core_code::type_table::{
        DrmtFunctionEntry, DrmtTypeDesc, append_drmt_chunk, encode_drmt_v1,
    };
    use dreamvm_core_heap::binary::alloc_binary_raw;

    #[test]
    fn cold_eep54_diagnostic_renders_expected_vs_actual_and_materializes_error_info_map() {
        // Setup: load the committed `arith.beam` fixture from
        // `dreamvm-test-support`, then attach a `DrmT` caller signature in
        // memory. The assertions afterwards run completely in-memory with
        // zero external I/O over the loaded module's heap.
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-support/fixtures/arith.beam");
        let plain_bytes = std::fs::read(fixture_path).expect("read arith.beam fixture");
        let atoms = AtomTable::with_bootstrap();
        let probe_mod = load_beam_module(&plain_bytes, &atoms).unwrap();
        let first_fn = &probe_mod.functions[0];
        let fn_name = atoms.resolve(first_fn.fun_atom).unwrap();
        let arity = first_fn.arity;

        let drmt = encode_drmt_v1(
            &[DrmtFunctionEntry {
                name: fn_name.clone(),
                arity,
                params: (0..arity).map(|_| DrmtTypeDesc::Int).collect(),
                ret: DrmtTypeDesc::Int,
            }],
            &[],
            &[],
        );
        let annotated = append_drmt_chunk(&plain_bytes, &drmt).unwrap();
        let caller_mod = load_beam_module(&annotated, &atoms).unwrap();
        let caller_entry_pc = caller_mod.functions[0].entry_pc;

        let mut server = CodeServer::new();
        server.register_module(caller_mod);
        let caller_mod_id = server
            .active_id_of(probe_mod.name_atom)
            .expect("registered caller mod_id");
        let lit_snap = server.global_literals();

        let mut heap = RegionOwner::with_literals(256, 64, lit_snap);
        let bad_bin = heap
            .with_heap_mut(|hm| alloc_binary_raw(hm, b"10"))
            .unwrap()
            .0;

        let caller_ref = server.get_by_id(caller_mod_id).unwrap();
        let frames = [CallFrame {
            caller_mod_id,
            ret_pc: caller_entry_pc + 1,
            saved_base: 0,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        }];
        let stack = StackView {
            module: caller_ref,
            pc: caller_entry_pc,
            call_frames: &frames,
            saved_words: &[],
        };
        let args = [RawWord::small(1), bad_bin];
        let exc = ColdExceptionView {
            reason_atom: "function_clause",
            callee_mod_atom: atoms.intern("lists"),
            callee_fun_atom: atoms.intern("seq"),
            live_args: &args,
            stack: &stack,
        };

        let rendered = render_eep54_exception(&exc, Some(&server), &heap, &atoms)
            .expect("EEP-54 mismatch diagnostic must be produced for lists:seq(1, <<\"10\">>)");
        assert!(rendered.contains("in function  lists:seq/2"), "{rendered}");
        assert!(
            rendered.contains("*** argument 2: expected integer(), got binary() (<<\"10\">>)"),
            "{rendered}"
        );
        assert!(rendered.contains("in call from "), "{rendered}");
        assert!(rendered.contains("spec: "), "{rendered}");

        let err_map = build_cold_eep54_error_info_map(&exc, Some(&server), &mut heap, &atoms)
            .expect("EEP-54 error_info FlatMap");
        let printed_bytes = heap
            .with_turn_read(err_map, |read, _| {
                dreamvm_core_heap::term_printer::render_term(
                    read, &atoms, None, err_map, 10_000, None,
                )
                .unwrap()
            })
            .unwrap();
        let printed = String::from_utf8(printed_bytes).unwrap();
        assert!(printed.contains("dreamvm_error_info"), "{printed}");
        assert!(printed.contains("format_error"), "{printed}");
        assert!(printed.contains("cause"), "{printed}");
    }

    #[test]
    fn render_backtrace_quotes_mfa_atoms_and_separates_match_ctx() {
        use dreamvm_core_word::{HeaderSubtag, HeaderWord, SPACE_YOUNG};

        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-support/fixtures/arith.beam");
        let plain_bytes = std::fs::read(fixture_path).expect("read arith.beam fixture");
        let atoms = AtomTable::with_bootstrap();
        let mut module = load_beam_module(&plain_bytes, &atoms).unwrap();
        module.name_atom = atoms.intern("weird\nmod");
        module.functions[0].fun_atom = atoms.intern("bad\tfun");
        let fn_entry = module.functions[0].entry_pc;
        let fn_offset = fn_entry.saturating_sub(module.functions[0].func_info_pc);
        let fn_arity = module.functions[0].arity;

        let mut heap = RegionOwner::with_capacity(64, 8);
        let match_ctx_idx = heap.young_top;
        heap.young[match_ctx_idx] = RawWord(HeaderWord::new(HeaderSubtag::MatchCtx, 0, 0).0);
        heap.young_top = match_ctx_idx + 1;
        let match_ctx_word = RawWord::direct(TAG_BOXED, SPACE_YOUNG, match_ctx_idx);

        let stack = StackView {
            module: &module,
            pc: fn_entry,
            call_frames: &[],
            saved_words: &[match_ctx_word],
        };
        let dump = render_backtrace(&stack, None, &heap, &atoms);
        let first_line = dump.lines().next().expect("program counter line");
        let expected_mfa = format!("'weird\\nmod':'bad\\tfun'/{fn_arity} + {fn_offset}");
        assert!(
            first_line.contains(&expected_mfa),
            "MFA atoms with control chars must stay quoted on one line ({expected_mfa}): {dump}"
        );
        assert!(
            dump.contains("y(0)     #MatchCtx<...>"),
            "HDR_MATCH_CTX must render separately from binary preview: {dump}"
        );
        assert!(
            !dump.contains("y(0)     <<...>>"),
            "HDR_MATCH_CTX must not fall into binary <<...>> preview: {dump}"
        );
    }
}
