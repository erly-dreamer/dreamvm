//! Tree-sitter-backed ExDoc attribute scanner.
//!
//! Walks the tree-sitter parse of an Elixir source file, identifies
//! `unary_operator(@) > call(identifier=<name>, arguments=...)` nodes whose
//! identifier matches one of the four recognised names, and dispatches on the
//! argument node shape to produce an [`AttributeBody`].
//!
//! ## AST shapes (confirmed by probe against tree-sitter-elixir 0.3.5)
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

use rizer_source::{ByteRange, Language, parse};

use crate::types::{AttributeBody, AttributeName, DocAttribute, DocAttributes};

/// Extract all ExDoc module-attribute calls from Elixir `source` text.
///
/// Parses `source` via `rizer_source::parse(Language::Elixir, source)`, walks
/// the resulting tree for `unary_operator` nodes whose inner `call` identifier
/// is one of `doc`, `moduledoc`, `typedoc`, `spec`, and returns a [`DocAttributes`]
/// with one [`DocAttribute`] per matching node, in source order.
///
/// The function is total: parse errors cause tree-sitter to insert `ERROR` /
/// `MISSING` nodes but the walk still surfaces any complete attribute calls that
/// were recovered. Empty source returns empty `DocAttributes`.
pub fn extract_docs(source: &str) -> DocAttributes {
    // rizer_source::parse panics on empty input via rowan's GreenNodeBuilder;
    // guard avoids that path. Remove if rizer-source gains an empty-input guard.
    if source.is_empty() {
        return DocAttributes {
            attributes: Vec::new(),
        };
    }
    let parsed = parse(Language::Elixir, source);
    let mut attributes: Vec<DocAttribute> = Vec::new();
    walk_node(parsed.tree.root_node(), source, &mut attributes);
    DocAttributes { attributes }
}

/// Returns `true` if `source` contains at least one recognised ExDoc
/// module-attribute call (`@doc`, `@moduledoc`, `@typedoc`, or `@spec`).
///
/// Implemented as an early-return walk; does not allocate the full result.
/// Per ADR 0018.
pub fn probe(source: &str) -> bool {
    // rizer_source::parse panics on empty input via rowan's GreenNodeBuilder;
    // guard avoids that path. Remove if rizer-source gains an empty-input guard.
    if source.is_empty() {
        return false;
    }
    let parsed = parse(Language::Elixir, source);
    probe_node(parsed.tree.root_node(), source)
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

/// Quick check: is this `unary_operator` a recognised attribute call?
fn is_recognised_attribute(unary: tree_sitter::Node<'_>, source: &str) -> bool {
    let Some(call) = first_named_call_child(unary) else {
        return false;
    };
    let Some(ident) = call.named_child(0) else {
        return false;
    };
    if ident.kind() != "identifier" {
        return false;
    }
    let name_text = &source[ident.start_byte()..ident.end_byte()];
    matches!(name_text, "doc" | "moduledoc" | "typedoc" | "spec")
}

// ---------------------------------------------------------------------------
// Attribute extraction
// ---------------------------------------------------------------------------

/// Attempt to extract a [`DocAttribute`] from a `unary_operator` node.
///
/// Returns `None` if the node is not a recognised attribute call (wrong inner
/// call identifier, missing arguments, etc.).
fn try_extract_attribute(unary: tree_sitter::Node<'_>, source: &str) -> Option<DocAttribute> {
    // The unary_operator node must have a `call` named child (after the `@` token).
    let call = first_named_call_child(unary)?;

    // First named child of the call is the identifier.
    let ident = call.named_child(0)?;
    if ident.kind() != "identifier" {
        return None;
    }
    let name_text = &source[ident.start_byte()..ident.end_byte()];
    let attr_name = match name_text {
        "doc" => AttributeName::Doc,
        "moduledoc" => AttributeName::Moduledoc,
        "typedoc" => AttributeName::Typedoc,
        "spec" => AttributeName::Spec,
        _ => return None,
    };

    // Second named child of the call is the arguments node.
    let arguments = call.named_child(1)?;
    if arguments.kind() != "arguments" {
        return None;
    }

    // The arguments node contains the actual argument expression as its first
    // named child.
    let arg = arguments.named_child(0)?;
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

/// The `unary_operator`'s first named child that has kind `"call"`.
///
/// The `@` token is an unnamed child; the call is the first (and only) named
/// child of the `unary_operator`.
fn first_named_call_child(unary: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let child = unary.named_child(0)?;
    if child.kind() == "call" {
        Some(child)
    } else {
        None
    }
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
/// For single-line strings: strips the outer delimiter characters and returns
/// the raw inner bytes (escape sequences remain unprocessed).
///
/// For triple-quoted heredocs (`"""`): strips the opening and closing `"""`
/// delimiters, then strips the leading indentation from each line per Elixir's
/// rule. The indentation of the closing `"""` determines how many leading
/// spaces are stripped from each content line.
///
/// The `quoted_content` node's text contains the raw source bytes between the
/// delimiters, including `\n` escapes as literal two-character sequences.
fn extract_string_body(string_node: tree_sitter::Node<'_>, source: &str) -> String {
    // Determine delimiter: `"""` for heredoc, `"` for regular string, `'` for charlist.
    let raw = &source[string_node.start_byte()..string_node.end_byte()];
    let is_heredoc = raw.starts_with("\"\"\"");

    // Collect the raw inner bytes between delimiters by taking the text of
    // ALL children except the opening and closing delimiter tokens.
    // This preserves escape_sequence bytes as-is (unprocessed), which is what
    // the scope doc requires.
    let inner = extract_inner_bytes(string_node, source);

    if is_heredoc {
        strip_heredoc_indent(&inner)
    } else {
        inner
    }
}

/// Collect the source bytes between the opening and closing delimiter tokens,
/// preserving escape sequences as raw text.
///
/// The `string` or `charlist` node's children are:
///   - opening delimiter token (unnamed, e.g. `"`, `"""`, `'`)
///   - zero or more `quoted_content` and `escape_sequence` named children
///   - closing delimiter token (unnamed)
///
/// We take the whole node's source bytes, then strip exactly the opening
/// delimiter length from the front and closing delimiter length from the back.
fn extract_inner_bytes(string_node: tree_sitter::Node<'_>, source: &str) -> String {
    let raw = &source[string_node.start_byte()..string_node.end_byte()];

    // Determine delimiter widths. Both single-quoted charlist and double-quoted
    // string use width 1; triple-quoted heredoc uses width 3.
    let (open_len, close_len) = if raw.starts_with("\"\"\"") {
        (3usize, 3usize)
    } else {
        (1, 1)
    };

    if raw.len() < open_len + close_len {
        return String::new();
    }
    raw[open_len..raw.len() - close_len].to_owned()
}

/// Strip heredoc leading indentation per Elixir's rule.
///
/// The raw `quoted_content` for a heredoc starts with a `\n` immediately after
/// the opening `"""`. The closing `"""` is on its own line, indented by the
/// amount that should be stripped from each content line.
///
/// Algorithm:
/// 1. The raw inner text starts with `\n` (the newline after `"""`).
/// 2. The last line of the inner text is the indentation before the closing
///    `"""` (which we stripped). That last "line" determines the indent prefix.
/// 3. Strip that indent prefix from the start of every other line.
/// 4. Drop the leading `\n` and the trailing empty line (the indent-only last line).
fn strip_heredoc_indent(inner: &str) -> String {
    // `inner` is: "\n  content line 1\n  content line 2\n  "
    // The trailing portion after the last "\n" is the indent-only piece.
    let indent = match inner.rfind('\n') {
        Some(idx) => &inner[idx + 1..],
        None => {
            // No newline: degenerate heredoc with no content lines.
            return String::new();
        }
    };

    // Collect content lines (everything before the last indent line).
    let content_part = match inner.rfind('\n') {
        Some(idx) => &inner[..idx],
        None => inner,
    };

    // Drop the leading newline (the one after the opening `"""`).
    let content_part = content_part.strip_prefix('\n').unwrap_or(content_part);

    if indent.is_empty() {
        // No indentation to strip.
        return content_part.to_owned();
    }

    // Strip the indent prefix from each line.
    let mut result = String::new();
    for (i, line) in content_part.split('\n').enumerate() {
        if i > 0 {
            result.push('\n');
        }
        if let Some(stripped) = line.strip_prefix(indent) {
            result.push_str(stripped);
        } else {
            result.push_str(line);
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
/// The scope doc specifies: `@doc :false` (explicit colon form) also maps to
/// `Hidden`. All other atom literals fall through to `Other`.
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
