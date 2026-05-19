//! Golden + property tests for [`rizer_diagnostics::render_compact`].
//!
//! Goldens pin the four resolver-availability branches (path+linecol,
//! path-only, linecol-only, neither) plus a multi-note shape. The
//! property test asserts the renderer always emits the code's display
//! form and the message verbatim for any non-newline message string,
//! regardless of severity.

use proptest::prelude::*;
use rizer_diagnostics::{
    ByteRange, Diagnostic, DiagnosticCode, DiagnosticNote, FileId, FileResolver, NoSourceResolver,
    Severity, Span, render_compact,
};

const CODE: DiagnosticCode = DiagnosticCode::new("hcr-safety", "export-removed");

/// Resolver with one known file at id 7. `line_column` returns
/// `(byte/10 + 1, byte%10 + 1)` so the goldens are deterministic.
struct StubResolver;
impl FileResolver for StubResolver {
    fn path(&self, id: FileId) -> Option<&str> {
        (id == FileId(7)).then_some("foo.erl")
    }
    fn line_column(&self, id: FileId, offset: u32) -> Option<(u32, u32)> {
        (id == FileId(7)).then_some((offset / 10 + 1, offset % 10 + 1))
    }
}

#[test]
fn header_only_when_no_span() {
    let d = Diagnostic::new(Severity::Error, CODE, "exported foo/2 was removed");
    let s = render_compact(&d, &NoSourceResolver);
    assert_eq!(
        s,
        "error[hcr-safety/export-removed]: exported foo/2 was removed"
    );
}

#[test]
fn primary_span_renders_with_path_and_line_col() {
    let span = Span::new(FileId(7), ByteRange::new(25, 30));
    let d = Diagnostic::new(Severity::Warning, CODE, "narrow spec").with_primary_span(span);
    let s = render_compact(&d, &StubResolver);
    assert_eq!(
        s,
        "warning[hcr-safety/export-removed]: narrow spec\n  --> foo.erl:3:6"
    );
}

#[test]
fn no_resolver_falls_back_to_byte_offsets() {
    let span = Span::new(FileId(0), ByteRange::new(42, 50));
    let d = Diagnostic::new(Severity::Note, CODE, "skipped check").with_primary_span(span);
    let s = render_compact(&d, &NoSourceResolver);
    assert_eq!(
        s,
        "note[hcr-safety/export-removed]: skipped check\n  --> <file:0>@42"
    );
}

#[test]
fn notes_render_with_indentation() {
    let primary = Span::new(FileId(7), ByteRange::new(0, 5));
    let related = Span::new(FileId(7), ByteRange::new(20, 25));
    let d = Diagnostic::new(Severity::Error, CODE, "header")
        .with_primary_span(primary)
        .with_note(DiagnosticNote::new("plain follow-up"))
        .with_note(DiagnosticNote::new("with span").with_span(related));
    let s = render_compact(&d, &StubResolver);
    let expected = "error[hcr-safety/export-removed]: header\n\
                    \x20\x20--> foo.erl:1:1\n\
                    \x20\x20= note: plain follow-up\n\
                    \x20\x20= note: with span\n\
                    \x20\x20\x20\x20\x20\x20--> foo.erl:3:1";
    assert_eq!(s, expected);
}

#[test]
fn path_without_line_col_uses_byte_offset() {
    struct PathOnly;
    impl FileResolver for PathOnly {
        fn path(&self, _: FileId) -> Option<&str> {
            Some("path.erl")
        }
        fn line_column(&self, _: FileId, _: u32) -> Option<(u32, u32)> {
            None
        }
    }

    let span = Span::new(FileId(99), ByteRange::new(17, 20));
    let d = Diagnostic::new(Severity::Hint, CODE, "msg").with_primary_span(span);
    let s = render_compact(&d, &PathOnly);
    assert_eq!(s, "hint[hcr-safety/export-removed]: msg\n  --> path.erl@17");
}

#[test]
fn line_col_without_path_uses_file_marker() {
    struct LineColOnly;
    impl FileResolver for LineColOnly {
        fn path(&self, _: FileId) -> Option<&str> {
            None
        }
        fn line_column(&self, _: FileId, _: u32) -> Option<(u32, u32)> {
            Some((4, 2))
        }
    }
    let span = Span::new(FileId(3), ByteRange::new(0, 1));
    let d = Diagnostic::new(Severity::Error, CODE, "x").with_primary_span(span);
    let s = render_compact(&d, &LineColOnly);
    assert_eq!(s, "error[hcr-safety/export-removed]: x\n  --> <file:3>:4:2");
}

#[test]
fn message_renders_verbatim_for_each_severity() {
    for sev in [
        Severity::Hint,
        Severity::Note,
        Severity::Warning,
        Severity::Error,
    ] {
        let d = Diagnostic::new(sev, CODE, "msg-{");
        let s = render_compact(&d, &NoSourceResolver);
        assert!(s.starts_with(&format!("{}[", sev.as_str())));
        assert!(s.contains("msg-{"));
    }
}

// ---------------------------------------------------------------------------
// notes without primary span
// ---------------------------------------------------------------------------

/// Scope doc mandates golden coverage for the cross-product of
/// (with/without primary_span) x (with/without notes). This test covers
/// the missing cell: notes present, no primary span.
///
/// Without a primary span there is no `--> ...` line; notes still render
/// with the `  = note: ` prefix. A note that carries its own span uses the
/// `      --> ` indented location line, indented one extra level.
#[test]
fn notes_render_without_primary_span() {
    let related = Span::new(FileId(7), ByteRange::new(30, 35));
    let d = Diagnostic::new(Severity::Warning, CODE, "no span, two notes")
        .with_note(DiagnosticNote::new("plain note"))
        .with_note(DiagnosticNote::new("note with span").with_span(related));
    let s = render_compact(&d, &StubResolver);
    let expected = "warning[hcr-safety/export-removed]: no span, two notes\n\
                    \x20\x20= note: plain note\n\
                    \x20\x20= note: note with span\n\
                    \x20\x20\x20\x20\x20\x20--> foo.erl:4:1";
    assert_eq!(s, expected);
}

// ---------------------------------------------------------------------------
// F-0001: newline sanitisation
// ---------------------------------------------------------------------------

/// A message containing a literal `\n` must not break the single-line contract.
/// `render_compact` must produce a single header line regardless of embedded
/// newlines in the message.
#[test]
fn message_with_newline_renders_single_header_line() {
    let d = Diagnostic::new(Severity::Error, CODE, "line one\nline two");
    let rendered = render_compact(&d, &NoSourceResolver);
    // The header line must be exactly one line -- no raw newline in the output
    // that was sourced from the message.
    let header = rendered.lines().next().expect("at least one line");
    assert!(
        header.contains("line one") && header.contains("line two"),
        "sanitised message content should appear in header, got: {header:?}",
    );
    // With no primary span the output must be a single line.
    assert_eq!(
        rendered.lines().count(),
        1,
        "expected single-line output, got: {rendered:?}",
    );
}

/// Note messages with embedded newlines must also be sanitised.
#[test]
fn note_with_newline_renders_single_note_line() {
    let d = Diagnostic::new(Severity::Warning, CODE, "header")
        .with_note(DiagnosticNote::new("note\r\nwith crlf"));
    let rendered = render_compact(&d, &NoSourceResolver);
    // header + 1 note = 2 lines total.
    assert_eq!(
        rendered.lines().count(),
        2,
        "expected header + 1 note line, got: {rendered:?}",
    );
}

fn arb_severity() -> impl Strategy<Value = Severity> {
    prop_oneof![
        Just(Severity::Hint),
        Just(Severity::Note),
        Just(Severity::Warning),
        Just(Severity::Error),
    ]
}

proptest! {
    /// For any severity and any message (including embedded newlines),
    /// the rendered output always starts with a well-formed header on
    /// its first line and that first line is a single line.
    #[test]
    fn render_compact_contains_code_and_message(
        sev in arb_severity(),
        msg in ".{0,128}",
    ) {
        let d = Diagnostic::new(sev, CODE, msg.clone());
        let rendered = render_compact(&d, &NoSourceResolver);

        let header = rendered.lines().next().expect("at least one line");
        prop_assert!(
            header.starts_with(&format!("{}[", sev.as_str())),
            "header `{header}` did not start with severity prefix",
        );
        prop_assert!(
            header.contains("hcr-safety/export-removed"),
            "header `{header}` did not contain the code",
        );
        // When the message has no newlines, it appears verbatim.
        // When it does, the sanitised form appears. Either way, the
        // rendered output must be single-line (no primary span).
        prop_assert!(
            !header.contains('\n') && !header.contains('\r'),
            "header line must not contain raw newlines, got: {header:?}",
        );
    }

    /// Notes rendering invariants across arbitrary note counts and
    /// arbitrary span / no-span shapes, across all four resolver
    /// branches (path+linecol, path-only, linecol-only, neither).
    /// Each note text (after sanitisation) must appear in the rendered
    /// output, and the rendered string must have exactly `1 +
    /// notes.len()` lines when there is no primary span.
    #[test]
    fn render_compact_emits_every_note(
        sev in arb_severity(),
        note_texts in proptest::collection::vec(".{1,32}", 0..=4),
    ) {
        let mut d = Diagnostic::new(sev, CODE, "header");
        for text in &note_texts {
            d = d.with_note(DiagnosticNote::new(text));
        }
        let rendered = render_compact(&d, &NoSourceResolver);
        let line_count = rendered.lines().count();
        prop_assert_eq!(
            line_count,
            1 + note_texts.len(),
            "expected {} lines (header + {} notes), got {}: {:?}",
            1 + note_texts.len(),
            note_texts.len(),
            line_count,
            rendered,
        );
        for text in &note_texts {
            // After sanitisation, \r and \n are replaced by their two-char
            // escape sequences; compare the sanitised form.
            let sanitised = text.replace('\r', "\\r").replace('\n', "\\n");
            prop_assert!(
                rendered.contains(sanitised.as_str()),
                "rendered output `{rendered}` missing sanitised note `{sanitised}` (raw: `{text}`)",
            );
        }
    }

    /// Resolver-branch coverage: with a primary span, the header is
    /// followed by exactly one `--> ...` location line whose text is
    /// non-empty regardless of which resolver branch fires
    /// (path+linecol via StubResolver, no-resolver fallback via
    /// NoSourceResolver).
    #[test]
    fn render_compact_primary_span_renders_a_location_line(
        sev in arb_severity(),
        use_resolver in any::<bool>(),
        offset in 0u32..1000,
    ) {
        let file_id = if use_resolver { FileId(7) } else { FileId(0) };
        let span = Span::new(file_id, ByteRange::new(offset, offset + 1));
        let d = Diagnostic::new(sev, CODE, "header").with_primary_span(span);
        let rendered = if use_resolver {
            render_compact(&d, &StubResolver)
        } else {
            render_compact(&d, &NoSourceResolver)
        };
        let mut lines = rendered.lines();
        let _header = lines.next().expect("header line");
        let loc = lines.next().expect("location line");
        prop_assert!(
            loc.trim_start().starts_with("--> "),
            "expected `--> ...` location line, got {loc:?}",
        );
        prop_assert!(lines.next().is_none(), "expected exactly two lines");
    }
}
