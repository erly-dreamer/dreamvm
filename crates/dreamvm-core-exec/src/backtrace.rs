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

use dreamvm_core_code::{CallFrame, CodeModule, CodeServer};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{AtomTable, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE};

/// The live stack a dump describes.
pub struct StackView<'a> {
    pub module: &'a CodeModule,
    pub pc: u32,
    pub call_frames: &'a [CallFrame],
    pub saved_words: &'a [RawWord],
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
    if let Some((sched, serial, slot)) = word.as_pid() {
        let id = (u32::from(sched) << 16) | (slot & 0xFFFF);
        return format!("<0.{id}.{serial}>");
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
