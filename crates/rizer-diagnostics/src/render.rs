//! Plain-text [`render_compact`] renderer.

use std::fmt::Write;

use crate::{Diagnostic, FileResolver, Span};

/// Render a diagnostic as a compact, grep-friendly plain-text block.
///
/// Format:
///
/// ```text
/// severity[namespace/slug]: message
///   --> path:line:col
///   = note: <note message>
///       --> path:line:col
/// ```
///
/// When the diagnostic has no `primary_span`, the `--> ...` line is omitted.
/// When the resolver returns no path for a file id, the path falls back to
/// `<file:N>` where `N` is the numeric `FileId`. When the resolver has a
/// path but no line/column data, the location renders as `path@<byte>` --
/// callers pinning the exact rendering should ensure their resolver is
/// consistent across calls.
///
/// The renderer never panics and never blocks. It allocates exactly one
/// `String` (the return value).
pub fn render_compact(diag: &Diagnostic, resolver: &dyn FileResolver) -> String {
    let mut out = String::with_capacity(estimate_capacity(diag));
    // Header: `severity[namespace/slug]: message`.
    // Sanitise embedded newlines so the line-oriented format is not broken.
    let _ = write!(
        out,
        "{}[{}]: {}",
        diag.severity.as_str(),
        diag.code,
        sanitise_message(&diag.message),
    );
    // Primary span on its own line.
    if let Some(span) = diag.primary_span {
        out.push('\n');
        out.push_str("  --> ");
        write_span_location(&mut out, span, resolver);
    }
    // Notes.
    for note in &diag.notes {
        out.push('\n');
        out.push_str("  = note: ");
        out.push_str(&sanitise_message(&note.message));
        if let Some(span) = note.span {
            out.push('\n');
            out.push_str("      --> ");
            write_span_location(&mut out, span, resolver);
        }
    }
    out
}

/// Replace `\r` and `\n` in a message string with their two-character visible
/// escape sequences (`\r`, `\n`) so a single message never breaks the
/// line-oriented `render_compact` contract.
fn sanitise_message(msg: &str) -> std::borrow::Cow<'_, str> {
    if msg.contains(['\n', '\r']) {
        std::borrow::Cow::Owned(msg.replace('\r', "\\r").replace('\n', "\\n"))
    } else {
        std::borrow::Cow::Borrowed(msg)
    }
}

fn write_span_location(out: &mut String, span: Span, resolver: &dyn FileResolver) {
    let path = resolver.path(span.file);
    match (path, resolver.line_column(span.file, span.range.start)) {
        (Some(p), Some((line, col))) => {
            let _ = write!(out, "{p}:{line}:{col}");
        }
        (Some(p), None) => {
            let _ = write!(out, "{p}@{}", span.range.start);
        }
        (None, Some((line, col))) => {
            // Path missing but line/col known: still useful to emit.
            let _ = write!(out, "<file:{}>:{line}:{col}", span.file.0);
        }
        (None, None) => {
            let _ = write!(out, "<file:{}>@{}", span.file.0, span.range.start);
        }
    }
}

fn estimate_capacity(diag: &Diagnostic) -> usize {
    // Header: severity (~8) + code (~32) + ": " + message + a little slack.
    let header = 8 + diag.code.namespace.len() + 1 + diag.code.slug.len() + 4 + diag.message.len();
    let span_line = if diag.primary_span.is_some() { 32 } else { 0 };
    let notes: usize = diag
        .notes
        .iter()
        .map(|n| 16 + n.message.len() + if n.span.is_some() { 32 } else { 0 })
        .sum();
    header + span_line + notes + 16
}

// Renderer goldens and property tests live in `tests/render_compact.rs`
// to keep `render.rs` free of test boilerplate.
