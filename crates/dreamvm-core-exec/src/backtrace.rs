//! `erlang:process_display(Pid, backtrace)` stack dumps (`process_display` and
//! `erts_stack_dump`, `erts/emulator/beam/erl_bif_info.c` / `erl_process.c`).
//!
//! OTP leaves the format "not further defined". DREAM follows its layout: the
//! current program counter, then one block per saved call frame with its return
//! address and saved `y` registers, ending at `<terminate process normally>`.
//! Addresses are instruction indices. Immediate terms print exactly; compound
//! terms print as their shape (`{...}/3`, `[...]`, `<<...>>`), because the dump
//! must not allocate on, or walk unbounded structure of, the process it describes.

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

fn location(module: &CodeModule, pc: u32, atoms: &AtomTable) -> String {
    let name = |a: u32| atoms.resolve(a).unwrap_or_default();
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
    use dreamvm_core_word::{HDR_BIG_INT, HDR_CLOSURE, HDR_EXTERNAL_ID, HDR_FLOAT, HDR_LOCAL_REF};
    match subtag {
        Some(HDR_BIG_INT) => "#Integer<...>",
        Some(HDR_FLOAT) => "#Float<...>",
        Some(HDR_CLOSURE) => "#Fun<...>",
        Some(HDR_LOCAL_REF) => "#Ref<...>",
        Some(HDR_EXTERNAL_ID) => "#ExternalId<...>",
        _ => "#Term<...>",
    }
}

fn quote_atom(text: &str) -> String {
    let mut chars = text.chars();
    let bare = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
    if bare {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}
