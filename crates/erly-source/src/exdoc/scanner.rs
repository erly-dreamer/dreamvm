//! Tree-sitter-backed ExDoc attribute scanner.
//!
//! Walks the tree-sitter parse of an Elixir source file, identifies
//! `unary_operator(@) > call(identifier=<name>, arguments=...)` nodes whose
//! identifier matches one of the four recognised names, and dispatches on the
//! argument node shape to produce an [`AttributeBody`].
//!
//! ## AST shapes (tree-sitter-elixir 0.3.5)
//!
//! - `@doc "text"` -> `unary_operator > call > arguments > string > quoted_content`
//! - `@doc false` -> `unary_operator > call > arguments > boolean` (kind `"boolean"`,
//!   unnamed child kind `"false"`)
//! - `@doc :false` -> `unary_operator > call > arguments > atom` (text `:false`)
//! - `@doc true` -> `unary_operator > call > arguments > boolean` (child kind `"true"`)
//! - `@doc since: "1.0"` -> `unary_operator > call > arguments > keywords`
//! - `@spec f(t()) :: t()` -> `unary_operator > call > arguments > binary_operator`
//! - `@doc ~S"..."` -> `unary_operator > call > arguments > sigil`
//! - `@typedoc 'charlist'` -> `unary_operator > call > arguments > charlist`
//! - Heredoc `"""..."""` -> `string` node with a single `quoted_content` child
//!   containing the raw indented text (indentation NOT stripped by tree-sitter;
//!   we do it per Elixir's rule).

use crate::{ByteRange, Language, parse, span::check_source_len};

use crate::exdoc::types::{AttributeBody, AttributeName, DocAttribute, DocAttributes};

/// Extract all ExDoc module-attribute calls from Elixir `source` text.
///
/// Parses `source` via `crate::parse(Language::Elixir, source)`, walks
/// the resulting tree for `unary_operator` nodes whose inner `call` identifier
/// is one of `doc`, `moduledoc`, `typedoc`, `spec`, and returns a [`DocAttributes`]
/// with one [`DocAttribute`] per matching node, in source order.
///
/// The function is total: parse errors cause tree-sitter to insert `ERROR` /
/// `MISSING` nodes but the walk still surfaces any complete attribute calls that
/// were recovered. Empty source returns empty `DocAttributes`.
pub fn extract_docs(source: &str) -> DocAttributes {
    let parsed = parse(Language::Elixir, source);
    let mut attributes: Vec<DocAttribute> = Vec::new();
    walk_node(parsed.tree.root_node(), source, &mut attributes);
    DocAttributes { attributes }
}

/// Returns `true` if `source` contains at least one recognised ExDoc
/// module-attribute call (`@doc`, `@moduledoc`, `@typedoc`, or `@spec`).
///
/// A byte prefilter rejects files without candidate spellings. Candidate
/// files use a bare tree-sitter parse and early-return walk, avoiding the
/// green tree, parse diagnostics, and kind-string storage built by
/// [`extract_docs`].
pub fn probe(source: &str) -> bool {
    check_source_len(source.len());
    if !has_probe_candidate(source) {
        return false;
    }

    let mut parser = tree_sitter::Parser::new();
    let language = tree_sitter_elixir::LANGUAGE.into();
    parser
        .set_language(&language)
        .expect("tree-sitter-elixir language must load");
    let Some(tree) = parser.parse(source, None) else {
        return false;
    };
    probe_node(tree.root_node(), source)
}

// ---------------------------------------------------------------------------
// Internal walk -- full extraction
// ---------------------------------------------------------------------------

fn walk_node(node: tree_sitter::Node<'_>, source: &str, out: &mut Vec<DocAttribute>) {
    if node.kind() == "unary_operator"
        && let Some(attr) = try_extract_attribute(node, source)
    {
        out.push(attr);
        // Recurse into children anyway -- nested defmodule blocks live inside
        // the tree of the outer module's body; the unary_operator for a nested
        // @doc lives as a descendant, not a sibling.
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_node(child, source, out);
    }
}

// ---------------------------------------------------------------------------
// Internal walk -- probe (early exit)
// ---------------------------------------------------------------------------

fn has_probe_candidate(source: &str) -> bool {
    source.as_bytes().contains(&b'@')
        && ["doc", "moduledoc", "typedoc", "spec"]
            .iter()
            .any(|name| source.contains(name))
}

fn probe_node(node: tree_sitter::Node<'_>, source: &str) -> bool {
    if node.kind() == "unary_operator" && is_recognised_attribute(node, source) {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if probe_node(child, source) {
            return true;
        }
    }
    false
}

/// Quick check: is this `unary_operator` a recognised attribute call with an
/// extractable argument?
fn is_recognised_attribute(unary: tree_sitter::Node<'_>, source: &str) -> bool {
    extract_attribute_call(unary, source).is_some()
}

// ---------------------------------------------------------------------------
// Attribute extraction
// ---------------------------------------------------------------------------

/// Extract the attribute name and first non-extra argument node from an
/// `@<name>(...)` `unary_operator` node.
fn extract_attribute_call<'a>(
    unary: tree_sitter::Node<'a>,
    source: &str,
) -> Option<(AttributeName, tree_sitter::Node<'a>)> {
    let op = unary.child_by_field_name("operator")?;
    if op.kind() != "@" {
        return None;
    }

    let call = unary.child_by_field_name("operand")?;
    if call.kind() != "call" {
        return None;
    }

    let target = call.child_by_field_name("target")?;
    if target.kind() != "identifier" {
        return None;
    }
    let name_text = &source[target.start_byte()..target.end_byte()];
    let attr_name = match name_text {
        "doc" => AttributeName::Doc,
        "moduledoc" => AttributeName::Moduledoc,
        "typedoc" => AttributeName::Typedoc,
        "spec" => AttributeName::Spec,
        _ => return None,
    };

    let mut call_cursor = call.walk();
    let arguments = call
        .named_children(&mut call_cursor)
        .find(|child| !child.is_extra() && child.kind() == "arguments")?;

    let mut args_cursor = arguments.walk();
    let arg = arguments
        .named_children(&mut args_cursor)
        .find(|child| !child.is_extra())?;

    Some((attr_name, arg))
}

/// Attempt to extract a [`DocAttribute`] from a `unary_operator` node.
///
/// Returns `None` if the node is not a recognised attribute call (wrong
/// operator, wrong inner call identifier, missing arguments, etc.).
fn try_extract_attribute(unary: tree_sitter::Node<'_>, source: &str) -> Option<DocAttribute> {
    let (attr_name, arg) = extract_attribute_call(unary, source)?;
    let body = classify_argument(arg, source);

    let start_line = unary.start_position().row as u32 + 1;
    let end_line = unary.end_position().row as u32 + 1;
    let span = ByteRange {
        start: unary.start_byte() as u32,
        end: unary.end_byte() as u32,
    };

    Some(DocAttribute {
        name: attr_name,
        body,
        start_line,
        end_line,
        span,
    })
}

// ---------------------------------------------------------------------------
// Argument shape classification
// ---------------------------------------------------------------------------

/// Classify an argument node into one of the three [`AttributeBody`] variants.
fn classify_argument(arg: tree_sitter::Node<'_>, source: &str) -> AttributeBody {
    match arg.kind() {
        "string" => AttributeBody::String(extract_string_body(arg, source)),
        "charlist" => AttributeBody::String(extract_string_body(arg, source)),
        "boolean" => classify_boolean(arg, source),
        "atom" => classify_atom(arg, source),
        "sigil" => {
            // Sigils fall through to Other: the sigil modifier changes
            // interpretation rules; the raw source slice is what we surface.
            AttributeBody::Other(raw_arg_slice(arg, source))
        }
        _ => {
            // keywords, binary_operator (spec signatures), complex expressions,
            // and everything else.
            AttributeBody::Other(raw_arg_slice(arg, source))
        }
    }
}

/// Extract the inner text of a `string` or `charlist` node.
///
/// For single-line strings and charlists: strips the outer delimiter characters
/// and returns the raw inner bytes (escape sequences remain unprocessed).
///
/// For triple-quoted heredocs (`"""` or `'''`): strips the opening and closing
/// delimiters, removes the opening header (optional horizontal whitespace plus
/// `\r\n` or `\n`), then strips the leading indentation from each line per
/// Elixir's rule. The indentation of the closing delimiter determines how many
/// leading horizontal-space characters are stripped from each content line.
///
/// The `quoted_content` node's text contains the raw source bytes between the
/// delimiters, including `\n` escapes as literal two-character sequences.
fn extract_string_body(string_node: tree_sitter::Node<'_>, source: &str) -> String {
    // Collect the raw inner bytes between delimiters, preserving escape_sequence
    // bytes verbatim as documented on `AttributeBody::String`.
    let (inner, is_heredoc) = extract_inner_bytes(string_node, source);

    if is_heredoc {
        strip_heredoc_indent(inner)
    } else {
        inner.to_owned()
    }
}

/// Collect the source bytes between the opening and closing delimiter tokens
/// and report whether the node is a triple-quoted heredoc (`"""` or `'''`),
/// preserving escape sequences as raw text.
fn extract_inner_bytes<'a>(string_node: tree_sitter::Node<'_>, source: &'a str) -> (&'a str, bool) {
    if let (Some(open), Some(close)) = (
        string_node.child_by_field_name("quoted_start"),
        string_node.child_by_field_name("quoted_end"),
    ) {
        let open_text = &source[open.start_byte()..open.end_byte()];
        let is_heredoc = matches!(open_text, "\"\"\"" | "'''");
        let start = open.end_byte();
        let end = close.start_byte();
        if start <= end && end <= source.len() {
            return (&source[start..end], is_heredoc);
        }
    }

    let raw = &source[string_node.start_byte()..string_node.end_byte()];
    let is_heredoc = raw.starts_with("\"\"\"") || raw.starts_with("'''");
    let (open_len, close_len) = if is_heredoc { (3usize, 3usize) } else { (1, 1) };

    if raw.len() < open_len + close_len {
        return ("", is_heredoc);
    }
    (&raw[open_len..raw.len() - close_len], is_heredoc)
}

/// Count the number of leading horizontal-space characters (`' '` or `'\t'`)
/// in `s`. Mirrors `is_horizontal_space` from `elixir_tokenizer.hrl:21`.
fn count_leading_horizontal_spaces(s: &str) -> usize {
    s.chars().take_while(|&c| c == ' ' || c == '\t').count()
}

/// Strip up to `count` leading horizontal-space characters from the content
/// portion of a line, then write the result plus the trailing newline (if any)
/// into `out`. Mirrors `trim_space` from `elixir_tokenizer.erl:1195-1200`.
///
/// `line` is a single logical line's text WITHOUT any trailing `'\n'`.
/// `has_newline` indicates whether the original line ended with `'\n'` (so the
/// caller can re-append it to `out` as needed).
///
/// Blank-line rule: if a `'\n'` is encountered while consuming horizontal
/// space, the consumed whitespace is discarded and the newline is preserved.
/// Here we never see an embedded `'\n'` inside `line` because we split
/// beforehand -- the "blank line" case manifests as an empty or
/// whitespace-only `line` paired with `has_newline = true`.
fn trim_space_into(line: &str, count: usize, has_newline: bool, out: &mut String) {
    let mut remaining = count;
    let mut chars = line.char_indices().peekable();
    // Consume up to `count` horizontal-space chars.
    while remaining > 0 {
        match chars.peek() {
            Some(&(_, c)) if c == ' ' || c == '\t' => {
                chars.next();
                remaining -= 1;
            }
            _ => break,
        }
    }
    // If the entire line was horizontal whitespace and it has a trailing '\n',
    // we discard the consumed whitespace (blank-line rule) and emit only '\n'.
    // chars.peek() == None means we consumed the whole line.
    if chars.peek().is_none() {
        // Line was fully consumed (all horizontal whitespace or empty).
        // Elixir discards the whitespace; the '\n' (if any) is preserved.
        if has_newline {
            out.push('\n');
        }
        return;
    }
    // Emit whatever remains after the stripped indent.
    let rest_start = chars.peek().map(|&(i, _)| i).unwrap_or(line.len());
    out.push_str(&line[rest_start..]);
    if has_newline {
        out.push('\n');
    }
}

/// Remove the opening heredoc header (`[' ' | '\t']* ("\r\n" | "\n")`) if
/// present, matching `elixir_tokenizer.erl`'s heredoc opening header rule.
fn strip_opening_heredoc_header(s: &str) -> &str {
    let after_ws = s.trim_start_matches([' ', '\t']);
    if let Some(rest) = after_ws.strip_prefix("\r\n") {
        rest
    } else if let Some(rest) = after_ws.strip_prefix('\n') {
        rest
    } else {
        s
    }
}

/// Strip heredoc leading indentation per Elixir's rule.
///
/// The raw inner bytes for a heredoc are:
///   `"\n  content line 1\n  content line 2\n  "`
///
/// The portion after the final `'\n'` is the indent-only line (spaces before
/// the closing `"""` or `'''`). Its character count is the indent level.
///
/// Algorithm (mirrors `elixir_tokenizer.erl` bin_heredoc + trim_space):
/// 1. Split at the last `'\n'`: the content is everything up to AND INCLUDING
///    that `'\n'` -- it belongs to the last content line, not the indent.
///    The closing indent follows after it.
/// 2. Count horizontal-space characters in the closing indent (`indent_count`).
///    Tabs and spaces are interchangeable per `elixir_tokenizer.hrl:21`.
/// 3. Strip the opening header (optional horizontal space + `\r\n` or `\n`).
/// 4. For each line, apply `trim_space` up to `indent_count` chars: consume
///    horizontal space, stop at non-space or end-of-content. Blank lines with
///    partial indentation get the partial stripped down to the newline.
///
/// The result preserves the trailing `'\n'` of the last content line, which
/// Elixir heredocs always include.
fn strip_heredoc_indent(inner: &str) -> String {
    // Find the last '\n': everything after it is the closing indent.
    let last_nl = match inner.rfind('\n') {
        Some(idx) => idx,
        None => {
            // No newline: tree-sitter shouldn't produce this for a heredoc,
            // but return inner verbatim rather than silently drop content.
            return inner.to_owned();
        }
    };

    // Closing indent: horizontal-space chars after the last '\n'.
    let closing_indent = &inner[last_nl + 1..];
    let indent_count = count_leading_horizontal_spaces(closing_indent);

    // Content = everything up to and INCLUDING the last '\n'.
    let content_with_leading_nl = &inner[..=last_nl];

    // Drop the opening header (horizontal spaces/tabs + CRLF/LF after `"""` or `'''`).
    let content = strip_opening_heredoc_header(content_with_leading_nl);

    if indent_count == 0 {
        // No indentation to strip.
        return content.to_owned();
    }

    // Walk line-by-line, applying trim_space to each.
    let mut result = String::with_capacity(content.len());
    let mut remaining = content;
    loop {
        match remaining.find('\n') {
            None => {
                // No trailing newline: emit stripped remainder and stop.
                trim_space_into(remaining, indent_count, false, &mut result);
                break;
            }
            Some(nl_pos) => {
                let line = &remaining[..nl_pos];
                trim_space_into(line, indent_count, true, &mut result);
                remaining = &remaining[nl_pos + 1..];
            }
        }
    }
    result
}

/// Classify a `boolean` node: `false` -> `Hidden`, `true` -> `Other("true")`.
///
/// tree-sitter-elixir represents `false` and `true` as a `boolean` node with
/// an unnamed child whose kind is `"false"` or `"true"`. We check the text of
/// the node directly.
fn classify_boolean(boolean_node: tree_sitter::Node<'_>, source: &str) -> AttributeBody {
    let text = &source[boolean_node.start_byte()..boolean_node.end_byte()];
    if text == "false" {
        AttributeBody::Hidden
    } else {
        // `true` or any other boolean literal surfaces as Other.
        AttributeBody::Other(text.to_owned())
    }
}

/// Classify an `atom` node: `:false` -> `Hidden`, anything else -> `Other`.
///
/// `AttributeBody::Hidden` specifies: `@doc :false` (explicit colon form) also
/// maps to `Hidden`. All other atom literals fall through to `Other`.
fn classify_atom(atom_node: tree_sitter::Node<'_>, source: &str) -> AttributeBody {
    let text = &source[atom_node.start_byte()..atom_node.end_byte()];
    if text == ":false" {
        AttributeBody::Hidden
    } else {
        AttributeBody::Other(text.to_owned())
    }
}

/// The raw source slice of an argument node, with leading/trailing whitespace
/// stripped.
fn raw_arg_slice(arg: tree_sitter::Node<'_>, source: &str) -> String {
    let text = &source[arg.start_byte()..arg.end_byte()];
    text.trim().to_owned()
}
