//! Rowan green-tree construction from a tree-sitter parse.
//!
//! The entry point is `build_green_tree`. It walks the tree-sitter tree
//! pre-order and produces:
//!
//! - A [`rowan::GreenNode`] whose structure mirrors the tree-sitter tree
//!   exactly: every tree-sitter node becomes a rowan node, every leaf becomes
//!   a rowan token.
//! - A `Vec<&'static str>` of raw tree-sitter `kind` strings in pre-order traversal
//!   order, parallel to the green tree's nodes. Callers that need
//!   grammar-level classification beyond the coarse [`SyntaxKind`] hash can
//!   index into this vec. Tree-sitter exposes node kinds as grammar-owned
//!   static strings, so collecting the sequence does not allocate each name.
//!
//! # SyntaxKind
//!
//! [`SyntaxKind`] is a newtype over `u16`. The numeric value is a stable hash
//! of the tree-sitter kind string (FNV-1a folded to u16, mod 65535). Because
//! the hash space is small, collisions are possible -- that is intentional. The
//! `SyntaxKind` is for rowan tree shape, not grammar dispatch. Grammar dispatch
//! belongs to `kind_strings`.
//!
//! The hash function is stable within a release but not guaranteed across
//! releases; treat values as opaque.

/// Rowan `SyntaxKind` tag for a node or token in the green tree.
///
/// The numeric value is a stable hash of the corresponding tree-sitter kind
/// string. Caller code should not match on numeric values; use
/// [`ParsedSource`](crate::ParsedSource)'s `kind_strings` field for
/// grammar-level classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxKind(pub u16);

impl From<SyntaxKind> for rowan::SyntaxKind {
    fn from(k: SyntaxKind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(k.0)
    }
}

impl From<rowan::SyntaxKind> for SyntaxKind {
    fn from(k: rowan::SyntaxKind) -> SyntaxKind {
        SyntaxKind(k.0)
    }
}

/// Language-agnostic rowan language tag.
///
/// Implements [`rowan::Language`] so that callers can work with fully typed
/// rowan nodes without depending on `rowan` directly (re-exported from
/// [`crate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowanLanguage {}

impl rowan::Language for RowanLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
        SyntaxKind(raw.0)
    }

    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind.0)
    }
}

/// The `SyntaxKind` hash value we use for synthetic gap tokens.
///
/// Gaps between tree-sitter nodes (whitespace, comments, or other source text
/// that tree-sitter treats as "extras" not attached to any named node) are
/// emitted as rowan tokens with this kind. The kind string recorded in
/// `kind_strings` is `"$gap"` so callers can distinguish them.
const GAP_KIND: &str = "$gap";

/// Walk the tree-sitter tree rooted at `root` and build a rowan green tree.
///
/// Returns a `(GreenNode, kind_strings)` pair:
///
/// - The `GreenNode` is a lossless representation of the source: every byte
///   appears exactly once, either as part of a tree-sitter node leaf or as a
///   synthetic gap token covering bytes that tree-sitter skips (whitespace,
///   extra tokens not attached to any named node in the tree).
/// - `kind_strings` lists every tree-sitter kind string in pre-order traversal
///   order, one entry per node/token in the green tree. Gap tokens use the
///   sentinel string `"$gap"`. Callers can index into this vec for
///   grammar-level classification.
///
/// # Lossless round-trip
///
/// `SyntaxNode::new_root(green).text().to_string() == source` is guaranteed
/// because every source byte is covered by exactly one rowan token, either from
/// a tree-sitter leaf or from a gap token.
///
/// # Panics
///
/// Does not panic on any tree-sitter input. Byte ranges come from tree-sitter
/// and are always valid indices into the source that was given to the parser.
pub(crate) fn build_green_tree(
    root: tree_sitter::Node<'_>,
    source: &str,
) -> (rowan::GreenNode, Vec<&'static str>) {
    let mut builder = rowan::GreenNodeBuilder::new();
    let mut kind_strings: Vec<&'static str> = Vec::new();

    if root.child_count() == 0 && source.is_empty() {
        // Empty source: tree-sitter produces a zero-child root. Without an
        // explicit wrap, walk_node would emit only a token via builder.token,
        // leaving rowan's GreenNodeBuilder::finish to panic for lack of a root.
        let kind = SyntaxKind(hash_kind(root.kind()));
        kind_strings.push(root.kind());
        builder.start_node(kind.into());
        builder.finish_node();
    } else {
        // Track the current byte position so we can fill gaps between nodes.
        let mut cursor_byte: usize = 0;
        walk_node(
            root,
            source,
            &mut builder,
            &mut kind_strings,
            &mut cursor_byte,
        );
        // Emit any trailing gap after the last tree-sitter node.
        emit_gap(
            cursor_byte,
            source.len(),
            source,
            &mut builder,
            &mut kind_strings,
        );
    }

    (builder.finish(), kind_strings)
}

fn walk_node(
    node: tree_sitter::Node<'_>,
    source: &str,
    builder: &mut rowan::GreenNodeBuilder<'static>,
    kind_strings: &mut Vec<&'static str>,
    cursor_byte: &mut usize,
) {
    // Fill any gap between the end of the previous sibling (or parent start)
    // and the start of this node.
    emit_gap(
        *cursor_byte,
        node.start_byte(),
        source,
        builder,
        kind_strings,
    );

    let kind = SyntaxKind(hash_kind(node.kind()));
    kind_strings.push(node.kind());

    if node.child_count() == 0 {
        // Leaf token: emit as a rowan token and advance the cursor.
        let text = &source[node.start_byte()..node.end_byte()];
        builder.token(kind.into(), text);
        *cursor_byte = node.end_byte();
    } else {
        // Interior node: open a rowan node, recurse into children, close.
        // We track the position locally within this node's children, then
        // restore cursor_byte to node.end_byte() so the caller can measure
        // any gap after this node.
        builder.start_node(kind.into());
        // Start tracking from the node's own start; the first child may not
        // immediately follow (tree-sitter can have leading trivia at the
        // grammar level). We rely on the child loop's gap-fill to cover this.
        let mut inner_byte = node.start_byte();
        let mut ts_cursor = node.walk();
        for child in node.children(&mut ts_cursor) {
            walk_node(child, source, builder, kind_strings, &mut inner_byte);
        }
        // Fill any gap between the last child and the end of this node.
        emit_gap(inner_byte, node.end_byte(), source, builder, kind_strings);
        *cursor_byte = node.end_byte();
        builder.finish_node();
    }
}

/// Emit a synthetic gap token covering `source[start..end]` if `start < end`.
///
/// Gap tokens represent source bytes that tree-sitter does not assign to any
/// node -- typically whitespace between tokens. They carry the `"$gap"` kind
/// string so callers can identify them.
fn emit_gap(
    start: usize,
    end: usize,
    source: &str,
    builder: &mut rowan::GreenNodeBuilder<'static>,
    kind_strings: &mut Vec<&'static str>,
) {
    if start < end {
        let text = &source[start..end];
        let kind = SyntaxKind(hash_kind(GAP_KIND));
        builder.token(kind.into(), text);
        kind_strings.push(GAP_KIND);
    }
}

/// Compute a stable u16 kind tag from a tree-sitter kind string.
///
/// Uses FNV-1a (32-bit) folded to the range `[1, 65535]` by taking the result
/// modulo 65535 and adding 1 (so 0 is never emitted; rowan reserves 0 for
/// tombstoning in some internal representations). Collisions are expected and
/// harmless -- the `SyntaxKind` is for tree shape, not grammar dispatch.
fn hash_kind(kind: &str) -> u16 {
    // FNV-1a, 32-bit variant.
    const FNV_OFFSET: u32 = 2_166_136_261;
    const FNV_PRIME: u32 = 16_777_619;
    let mut hash = FNV_OFFSET;
    for byte in kind.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    // Map to [1, 65535]: non-zero so rowan never sees 0 from us.
    (hash % 65535 + 1) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_kind_is_nonzero() {
        // The hash must never return 0 for any input, including the empty string.
        assert_ne!(hash_kind(""), 0);
        assert_ne!(hash_kind("ERROR"), 0);
        assert_ne!(hash_kind("source_file"), 0);
        assert_ne!(hash_kind("function_clause"), 0);
    }

    #[test]
    fn hash_kind_is_stable() {
        // Same input -> same output every time.
        assert_eq!(hash_kind("source_file"), hash_kind("source_file"));
        assert_eq!(hash_kind("comment"), hash_kind("comment"));
        assert_eq!(hash_kind("ERROR"), hash_kind("ERROR"));
    }

    #[test]
    fn syntax_kind_round_trips_through_rowan() {
        let sk = SyntaxKind(42);
        let raw: rowan::SyntaxKind = sk.into();
        let back: SyntaxKind = raw.into();
        assert_eq!(back, sk);
    }
}
