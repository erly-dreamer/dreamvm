//! Term-free owned BER document used by the BER BIF renderer.
//!
//! Internal representation used by `decode_ber_tlv` to parse BER TLV bytes
//! into an intermediate node tree before term construction.

use std::ops::Range;

/// Deepest zero-based BER recursion depth accepted by pinned OTP 29.0.5.
///
/// OTP's x86_64 NIF stack guard accepts 511 constructed wrappers and rejects
/// the next child. Since DREAM's parser is iterative, this explicit bound
/// preserves the NIF's observable `unknown` failure instead of protecting the
/// Rust stack.
const MAX_DEPTH: usize = 511;

/// A flat, owned BER document containing one decoded root element.
///
/// The source bytes are retained once. Nodes refer to them by ranges, and
/// constructed nodes retain ordered child IDs rather than owning recursive
/// subtrees. Bytes after the first complete root are retained as the document's
/// rest range, matching `asn1rt_nif:decode_ber_tlv/1`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BerDocument<'a> {
    source: &'a [u8],
    nodes: Vec<BerNode>,
    root: BerNodeId,
    rest_range: Range<usize>,
}

impl<'a> BerDocument<'a> {
    /// Decode one BER element from borrowed source bytes (`0` byte copies).
    ///
    /// Acceptance, failure reasons, and failure positions match the BER parser
    /// used by DREAM's `asn1rt_nif:decode_ber_tlv/1` BIF. The parser uses an
    /// explicit heap-backed frame stack, so constructed nesting does not use
    /// the Rust call stack.
    pub(crate) fn decode(source: &'a [u8]) -> Result<Self, BerDecodeFailure> {
        let (nodes, root, rest_range) = {
            let mut parser = Parser::new(source);
            let root = parser.parse_one()?;
            let rest_range = parser.cursor..source.len();
            (parser.nodes, root, rest_range)
        };
        Ok(Self {
            source,
            nodes,
            root,
            rest_range,
        })
    }

    /// Return the root node ID.
    pub(crate) fn root(&self) -> BerNodeId {
        self.root
    }

    /// Iterate over nodes in source preorder for the immediate BIF renderer.
    pub(crate) fn nodes(
        &self,
    ) -> impl DoubleEndedIterator<Item = (BerNodeId, &BerNode)> + ExactSizeIterator {
        self.nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (BerNodeId(index), node))
    }

    /// Return the source bytes after the decoded root element.
    pub(crate) fn rest(&self) -> &'a [u8] {
        &self.source[self.rest_range.clone()]
    }

    /// Return a node's content bytes.
    ///
    /// For a constructed indefinite element this excludes its end-of-contents
    /// marker. For a constructed definite element it is the complete encoded
    /// child sequence. Primitive nodes return their payload bytes.
    pub(crate) fn content(&self, id: BerNodeId) -> Option<&'a [u8]> {
        let node = self.nodes.get(id.0)?;
        Some(&self.source[node.content_range.clone()])
    }
}

/// An opaque node ID qualified by its owning [`BerDocument`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct BerNodeId(usize);

impl BerNodeId {
    pub(crate) fn index(self) -> usize {
        self.0
    }
}

/// Primitive or constructed tag form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BerForm {
    /// The content is an uninterpreted byte string.
    Primitive,
    /// The content is an ordered sequence of nested BER elements.
    Constructed,
}

/// One BER element in an owned [`BerDocument`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BerNode {
    otp_tag_uint: u32,
    form: BerForm,
    content_range: Range<usize>,
    children: Vec<BerNodeId>,
}

impl BerNode {
    /// Return the primitive or constructed form.
    pub(crate) fn form(&self) -> BerForm {
        self.form
    }

    /// Return ordered direct child IDs.
    pub(crate) fn children(&self) -> &[BerNodeId] {
        &self.children
    }

    pub(crate) fn otp_tag_uint(&self) -> u32 {
        self.otp_tag_uint
    }
}

/// OTP-compatible BER decode failure reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BerFailureReason {
    /// The tag field is invalid.
    InvalidTag,
    /// The length field or indefinite boundary is invalid.
    InvalidLength,
    /// The value is truncated or crosses its active constructed boundary.
    InvalidValue,
    /// The explicit nesting bound was exceeded.
    Unknown,
}

impl BerFailureReason {
    pub(crate) fn otp_atom(self) -> &'static str {
        match self {
            Self::InvalidTag => "invalid_tag",
            Self::InvalidLength => "invalid_length",
            Self::InvalidValue => "invalid_value",
            Self::Unknown => "unknown",
        }
    }
}

/// A BER failure with the exact cursor position reported by the BIF parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BerDecodeFailure {
    reason: BerFailureReason,
    position: usize,
}

impl BerDecodeFailure {
    /// Return the failure reason.
    pub(crate) fn reason(self) -> BerFailureReason {
        self.reason
    }

    /// Return the byte cursor at which the failure was detected.
    pub(crate) fn position(self) -> usize {
        self.position
    }

    fn tag(position: usize) -> Self {
        Self {
            reason: BerFailureReason::InvalidTag,
            position,
        }
    }

    fn length(position: usize) -> Self {
        Self {
            reason: BerFailureReason::InvalidLength,
            position,
        }
    }

    fn value(position: usize) -> Self {
        Self {
            reason: BerFailureReason::InvalidValue,
            position,
        }
    }

    fn unknown(position: usize) -> Self {
        Self {
            reason: BerFailureReason::Unknown,
            position,
        }
    }
}

struct Parser<'a> {
    source: &'a [u8],
    cursor: usize,
    nodes: Vec<BerNode>,
}

impl<'a> Parser<'a> {
    fn new(source: &'a [u8]) -> Self {
        Self {
            source,
            cursor: 0,
            nodes: Vec::with_capacity(32),
        }
    }

    fn parse_one(&mut self) -> Result<BerNodeId, BerDecodeFailure> {
        let source_len = self.source.len();
        let (root, root_frame) = self.start_node(0, source_len)?;
        let Some(frame) = root_frame else {
            return Ok(root);
        };
        let mut frames = Vec::with_capacity(32);
        frames.push(frame);
        let mut completed = None;

        loop {
            if let Some(child) = completed.take() {
                let Some(parent) = frames.last() else {
                    debug_assert_eq!(child, root);
                    return Ok(root);
                };
                self.nodes[parent.node.0].children.push(child);
                if matches!(parent.boundary, ConstructedBoundary::Indefinite { .. })
                    && self.cursor + 1 >= parent.active_bound
                {
                    return Err(BerDecodeFailure::length(self.cursor));
                }
            }

            let Some(parent) = frames.last().copied() else {
                return Ok(root);
            };
            match parent.boundary {
                ConstructedBoundary::Definite { end } => {
                    if self.cursor == end {
                        let finished = frames.pop().expect("observed parent frame");
                        debug_assert_eq!(finished.node, parent.node);
                        completed = Some(parent.node);
                        continue;
                    }
                    debug_assert!(self.cursor < end);
                    let (child, child_frame) = self.start_node(parent.depth + 1, end)?;
                    if let Some(frame) = child_frame {
                        frames.push(frame);
                    } else {
                        completed = Some(child);
                    }
                }
                ConstructedBoundary::Indefinite { content_start } => {
                    if self.source[self.cursor] == 0 && self.source[self.cursor + 1] == 0 {
                        let eoc_start = self.cursor;
                        self.cursor += 2;
                        let node = &mut self.nodes[parent.node.0];
                        node.content_range = content_start..eoc_start;
                        let finished = frames.pop().expect("observed parent frame");
                        debug_assert_eq!(finished.node, parent.node);
                        completed = Some(parent.node);
                        continue;
                    }
                    let (child, child_frame) =
                        self.start_node(parent.depth + 1, parent.active_bound)?;
                    if let Some(frame) = child_frame {
                        frames.push(frame);
                    } else {
                        completed = Some(child);
                    }
                }
            }
        }
    }

    fn start_node(
        &mut self,
        depth: usize,
        active_bound: usize,
    ) -> Result<(BerNodeId, Option<ConstructedFrame>), BerDecodeFailure> {
        if self.cursor + 2 > active_bound {
            return Err(BerDecodeFailure::value(self.cursor));
        }

        let (otp_tag_uint, form) = self.decode_tag()?;
        if self.cursor >= active_bound {
            return Err(BerDecodeFailure::tag(self.cursor));
        }
        if depth > MAX_DEPTH {
            return Err(BerDecodeFailure::unknown(self.cursor));
        }
        let len_byte = self.source[self.cursor];
        let (content_start, boundary) = if len_byte & 0x80 == 0 {
            let len = usize::from(len_byte);
            if len > active_bound.saturating_sub(self.cursor + 1) {
                return Err(BerDecodeFailure::value(self.cursor));
            }
            self.cursor += 1;
            let content_start = self.cursor;
            (
                content_start,
                ParsedBoundary::Definite {
                    end: content_start + len,
                },
            )
        } else if len_byte == 0x80 {
            self.cursor += 1;
            if self.cursor + 1 >= active_bound || form == BerForm::Primitive {
                return Err(BerDecodeFailure::length(self.cursor));
            }
            (self.cursor, ParsedBoundary::Indefinite)
        } else {
            let lenoflen = usize::from(len_byte & 0x7f);
            if lenoflen > active_bound.saturating_sub(self.cursor + 1) {
                return Err(BerDecodeFailure::length(self.cursor));
            }
            let mut len = 0u32;
            for _ in 0..lenoflen {
                self.cursor += 1;
                if len >= (1u32 << 24) {
                    return Err(BerDecodeFailure::length(self.cursor));
                }
                len = (len << 8) + u32::from(self.source[self.cursor]);
            }
            if len as usize > active_bound.saturating_sub(self.cursor + 1) {
                return Err(BerDecodeFailure::value(self.cursor));
            }
            self.cursor += 1;
            let content_start = self.cursor;
            (
                content_start,
                ParsedBoundary::Definite {
                    end: content_start + len as usize,
                },
            )
        };

        let node = BerNodeId(self.nodes.len());
        match (form, boundary) {
            (BerForm::Primitive, ParsedBoundary::Definite { end }) => {
                self.nodes.push(BerNode {
                    otp_tag_uint,
                    form,
                    content_range: content_start..end,
                    children: Vec::new(),
                });
                self.cursor = end;
                Ok((node, None))
            }
            (BerForm::Constructed, ParsedBoundary::Definite { end }) => {
                self.nodes.push(BerNode {
                    otp_tag_uint,
                    form,
                    content_range: content_start..end,
                    children: Vec::new(),
                });
                Ok((
                    node,
                    Some(ConstructedFrame {
                        node,
                        depth,
                        active_bound: end,
                        boundary: ConstructedBoundary::Definite { end },
                    }),
                ))
            }
            (BerForm::Constructed, ParsedBoundary::Indefinite) => {
                self.nodes.push(BerNode {
                    otp_tag_uint,
                    form,
                    content_range: content_start..content_start,
                    children: Vec::new(),
                });
                Ok((
                    node,
                    Some(ConstructedFrame {
                        node,
                        depth,
                        active_bound,
                        boundary: ConstructedBoundary::Indefinite { content_start },
                    }),
                ))
            }
            (BerForm::Primitive, ParsedBoundary::Indefinite) => {
                unreachable!("primitive indefinite length is rejected before node construction")
            }
        }
    }

    fn decode_tag(&mut self) -> Result<(u32, BerForm), BerDecodeFailure> {
        let first = self.source[self.cursor];
        let class_bits = match first & 0xc0 {
            0x00 => 0u32,
            0x40 => 1 << 16,
            0x80 => 2 << 16,
            0xc0 => 3 << 16,
            _ => unreachable!("class mask is exhaustive"),
        };
        let form = if first & 0x20 == 0 {
            BerForm::Primitive
        } else {
            BerForm::Constructed
        };
        let short_number = u32::from(first & 0x1f);
        if short_number < 31 {
            self.cursor += 1;
            return Ok((class_bits | short_number, form));
        }

        // Match OTP's narrow decoder and the former BIF parser exactly: the
        // long form accepts at most two tag-number octets and requires one
        // additional byte to remain for the length field.
        if self.cursor + 3 > self.source.len() {
            return Err(BerDecodeFailure::value(self.cursor));
        }
        self.cursor += 1;
        let mut number = 0;
        let first_number_octet = u32::from(self.source[self.cursor]);
        if first_number_octet >= 128 {
            number |= (first_number_octet & 0x7f) << 7;
            self.cursor += 1;
        }
        let final_number_octet = u32::from(self.source[self.cursor]);
        if final_number_octet >= 128 {
            return Err(BerDecodeFailure::tag(self.cursor));
        }
        number |= final_number_octet;
        self.cursor += 1;
        Ok((class_bits | number, form))
    }
}

#[derive(Clone, Copy)]
struct ConstructedFrame {
    node: BerNodeId,
    depth: usize,
    active_bound: usize,
    boundary: ConstructedBoundary,
}

#[derive(Clone, Copy)]
enum ConstructedBoundary {
    Definite { end: usize },
    Indefinite { content_start: usize },
}

enum ParsedBoundary {
    Definite { end: usize },
    Indefinite,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nested_indefinite_ber(depth: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(depth * 4 + 3);
        for _ in 0..depth {
            bytes.extend_from_slice(&[0xa0, 0x80]);
        }
        bytes.extend_from_slice(&[0x02, 0x01, 0x00]);
        for _ in 0..depth {
            bytes.extend_from_slice(&[0x00, 0x00]);
        }
        bytes
    }

    #[test]
    fn definite_tree_retains_preorder_children_and_rest() {
        let document =
            BerDocument::decode(&[0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02, 0xde, 0xad])
                .expect("definite sequence must decode");
        let root = document.root();
        let nodes: Vec<_> = document.nodes().collect();
        let root_node = nodes[root.0].1;

        assert_eq!(root_node.otp_tag_uint(), 16);
        assert_eq!(root_node.form(), BerForm::Constructed);
        assert_eq!(root_node.children().len(), 2);
        assert_eq!(document.rest(), [0xde, 0xad]);

        let child0 = root_node.children()[0];
        let child1 = root_node.children()[1];
        let first = nodes[child0.0].1;
        let second = nodes[child1.0].1;
        assert_eq!(first.otp_tag_uint(), 2);
        assert_eq!(first.form(), BerForm::Primitive);
        assert_eq!(second.otp_tag_uint(), 2);
        assert_eq!(second.form(), BerForm::Primitive);
        assert_eq!(document.content(child0), Some(&[1][..]));
        assert_eq!(document.content(child1), Some(&[2][..]));
    }

    #[test]
    fn indefinite_tree_retains_content_and_rest() {
        let document = BerDocument::decode(&[0xa0, 0x80, 0x02, 0x01, 0x07, 0x00, 0x00, 0xaa])
            .expect("indefinite constructed element must decode");
        let nodes: Vec<_> = document.nodes().collect();
        let root = nodes[document.root().0].1;

        assert_eq!(root.otp_tag_uint(), 2 << 16);
        assert_eq!(root.form(), BerForm::Constructed);
        assert_eq!(root.children().len(), 1);
        let child = root.children()[0];
        assert_eq!(nodes[child.0].1.otp_tag_uint(), 2);
        assert_eq!(document.content(child), Some(&[7][..]));
        assert_eq!(document.rest(), [0xaa]);
    }

    #[test]
    fn long_tag_and_long_length_forms_decode_expected_tags_and_content() {
        let long_tag = BerDocument::decode(&[0x9f, 0x81, 0x01, 0x01, 0xaa])
            .expect("two-octet long tag number must decode");
        let nodes: Vec<_> = long_tag.nodes().collect();
        let node = nodes[long_tag.root().0].1;
        assert_eq!(node.otp_tag_uint(), (2 << 16) | 129);
        assert_eq!(node.form(), BerForm::Primitive);
        assert_eq!(long_tag.content(long_tag.root()), Some(&[0xaa][..]));

        let long_length = BerDocument::decode(&[0x04, 0x81, 0x01, 0xff])
            .expect("long definite length must decode");
        let nodes: Vec<_> = long_length.nodes().collect();
        let node = nodes[long_length.root().0].1;
        assert_eq!(node.otp_tag_uint(), 4);
        assert_eq!(node.form(), BerForm::Primitive);
        assert_eq!(long_length.content(long_length.root()), Some(&[0xff][..]));
    }

    #[test]
    fn malformed_inputs_keep_the_existing_reason_and_position_contract() {
        let cases = [
            (
                vec![0x02],
                BerFailureReason::InvalidValue,
                0,
                "truncated TLV",
            ),
            (
                vec![0x02, 0x05, 0x00],
                BerFailureReason::InvalidValue,
                1,
                "value overrun",
            ),
            (
                vec![0x02, 0x80, 0x00, 0x00],
                BerFailureReason::InvalidLength,
                2,
                "primitive indefinite length",
            ),
            (
                vec![0x1f, 0xff, 0xff, 0xff],
                BerFailureReason::InvalidTag,
                2,
                "oversized long tag",
            ),
            (
                vec![0x02, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
                BerFailureReason::InvalidLength,
                6,
                "length accumulator overflow",
            ),
            (
                vec![0xa0, 0x80, 0x02, 0x01, 0x01],
                BerFailureReason::InvalidLength,
                5,
                "missing indefinite EOC",
            ),
        ];

        for (bytes, expected_reason, expected_position, label) in cases {
            let failure = BerDocument::decode(&bytes).expect_err(label);
            assert_eq!(failure.reason(), expected_reason, "{label}");
            assert_eq!(failure.position(), expected_position, "{label}");
        }
    }

    #[test]
    fn pinned_otp_decode_depth_boundary_is_exact() {
        let ok_bytes = nested_indefinite_ber(511);
        BerDocument::decode(&ok_bytes).expect("pinned OTP accepts 511 constructed wrappers");
        let bad_bytes = nested_indefinite_ber(512);
        let failure = BerDocument::decode(&bad_bytes)
            .expect_err("pinned OTP rejects the next recursive child");
        assert_eq!(failure.reason(), BerFailureReason::Unknown);
        assert_eq!(failure.position(), 1_025);
    }
}
