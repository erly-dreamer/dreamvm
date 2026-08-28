//! Term-free owned BER document used by the BER BIF renderer.
//!
//! This module is public only so same-layer workspace consumers can share the
//! exact BER acceptance and source-boundary authority. It is hidden from the
//! generated public documentation and is not a raw `Term` construction API.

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
pub struct BerDocument {
    source: Vec<u8>,
    nodes: Vec<BerNode>,
    root: BerNodeId,
    rest_range: Range<usize>,
}

impl BerDocument {
    /// Decode one BER element from owned source bytes.
    ///
    /// Acceptance, failure reasons, and failure positions match the BER parser
    /// used by DREAM's `asn1rt_nif:decode_ber_tlv/1` BIF. The parser uses an
    /// explicit heap-backed frame stack, so constructed nesting does not use
    /// the Rust call stack.
    pub fn decode(source: Vec<u8>) -> Result<Self, BerDecodeFailure> {
        let (nodes, root, rest_range) = {
            let mut parser = Parser::new(&source);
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

    /// Return the complete retained source bytes.
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// Return the root node ID.
    pub fn root(&self) -> BerNodeId {
        self.root
    }

    /// Resolve a node ID owned by this document.
    pub fn node(&self, id: BerNodeId) -> Option<&BerNode> {
        self.nodes.get(id.0)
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
    pub fn rest(&self) -> &[u8] {
        &self.source[self.rest_range.clone()]
    }

    /// Return the source range after the decoded root element.
    pub fn rest_range(&self) -> Range<usize> {
        self.rest_range.clone()
    }

    /// Return a node's content bytes.
    ///
    /// For a constructed indefinite element this excludes its end-of-contents
    /// marker. For a constructed definite element it is the complete encoded
    /// child sequence. Primitive nodes return their payload bytes.
    pub fn content(&self, id: BerNodeId) -> Option<&[u8]> {
        let node = self.node(id)?;
        Some(&self.source[node.content_range.clone()])
    }
}

/// An opaque node ID qualified by its owning [`BerDocument`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BerNodeId(usize);

impl BerNodeId {
    pub(crate) fn index(self) -> usize {
        self.0
    }
}

/// ASN.1 tag class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BerTagClass {
    /// Universal tag class.
    Universal,
    /// Application tag class.
    Application,
    /// Context-specific tag class.
    ContextSpecific,
    /// Private tag class.
    Private,
}

impl BerTagClass {
    pub(crate) fn otp_class_bits(self) -> u32 {
        match self {
            Self::Universal => 0,
            Self::Application => 1 << 16,
            Self::ContextSpecific => 2 << 16,
            Self::Private => 3 << 16,
        }
    }
}

/// Primitive or constructed tag form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BerForm {
    /// The content is an uninterpreted byte string.
    Primitive,
    /// The content is an ordered sequence of nested BER elements.
    Constructed,
}

/// Physical tag-number encoding used by the source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BerTagEncoding {
    /// The tag number is carried in the first tag octet.
    Short,
    /// The tag number uses subsequent base-128 octets.
    Long {
        /// Number of tag-number octets after the first tag octet.
        octets: usize,
    },
}

/// Physical length encoding used by the source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BerLengthEncoding {
    /// Definite length carried in the first length octet.
    Short,
    /// Definite length carried in subsequent big-endian octets.
    Long {
        /// Number of length octets after the first length octet.
        octets: usize,
    },
    /// Constructed indefinite length terminated by end-of-contents.
    Indefinite,
}

/// One BER element in an owned [`BerDocument`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BerNode {
    class: BerTagClass,
    number: u32,
    form: BerForm,
    tag_encoding: BerTagEncoding,
    length_encoding: BerLengthEncoding,
    tag_range: Range<usize>,
    length_range: Range<usize>,
    content_range: Range<usize>,
    source_range: Range<usize>,
    end_of_contents_range: Option<Range<usize>>,
    children: Vec<BerNodeId>,
}

impl BerNode {
    /// Return the tag class.
    pub fn class(&self) -> BerTagClass {
        self.class
    }

    /// Return the decoded tag number without class or form bits.
    pub fn number(&self) -> u32 {
        self.number
    }

    /// Return the primitive or constructed form.
    pub fn form(&self) -> BerForm {
        self.form
    }

    /// Return the physical tag-number encoding.
    pub fn tag_encoding(&self) -> BerTagEncoding {
        self.tag_encoding
    }

    /// Return the physical length encoding.
    pub fn length_encoding(&self) -> BerLengthEncoding {
        self.length_encoding
    }

    /// Return the tag field's source range.
    pub fn tag_range(&self) -> Range<usize> {
        self.tag_range.clone()
    }

    /// Return the length field's source range.
    pub fn length_range(&self) -> Range<usize> {
        self.length_range.clone()
    }

    /// Return the content field's source range.
    pub fn content_range(&self) -> Range<usize> {
        self.content_range.clone()
    }

    /// Return the complete element's source range.
    ///
    /// An indefinite element's range includes its end-of-contents marker.
    pub fn source_range(&self) -> Range<usize> {
        self.source_range.clone()
    }

    /// Return the end-of-contents source range for an indefinite element.
    pub fn end_of_contents_range(&self) -> Option<Range<usize>> {
        self.end_of_contents_range.clone()
    }

    /// Return ordered direct child IDs.
    pub fn children(&self) -> &[BerNodeId] {
        &self.children
    }

    pub(crate) fn otp_tag_uint(&self) -> u32 {
        self.class.otp_class_bits() | self.number
    }
}

/// OTP-compatible BER decode failure reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BerFailureReason {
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
pub struct BerDecodeFailure {
    reason: BerFailureReason,
    position: usize,
}

impl BerDecodeFailure {
    /// Return the failure reason.
    pub fn reason(self) -> BerFailureReason {
        self.reason
    }

    /// Return the byte cursor at which the failure was detected.
    pub fn position(self) -> usize {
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
        let mut frames = Vec::with_capacity(32);
        if let Some(frame) = root_frame {
            frames.push(frame);
        } else {
            return Ok(root);
        }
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
                        node.source_range.end = self.cursor;
                        node.end_of_contents_range = Some(eoc_start..self.cursor);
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
        let node_start = self.cursor;
        if self.cursor + 2 > active_bound {
            return Err(BerDecodeFailure::value(self.cursor));
        }

        let (class, number, form, tag_encoding, tag_range) = self.decode_tag()?;
        if self.cursor >= active_bound {
            return Err(BerDecodeFailure::tag(self.cursor));
        }
        if depth > MAX_DEPTH {
            return Err(BerDecodeFailure::unknown(self.cursor));
        }
        let length_start = self.cursor;
        let len_byte = self.source[self.cursor];
        let (length_encoding, content_start, boundary) = if len_byte & 0x80 == 0 {
            let len = usize::from(len_byte);
            if len > active_bound.saturating_sub(self.cursor + 1) {
                return Err(BerDecodeFailure::value(self.cursor));
            }
            self.cursor += 1;
            let content_start = self.cursor;
            (
                BerLengthEncoding::Short,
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
            (
                BerLengthEncoding::Indefinite,
                self.cursor,
                ParsedBoundary::Indefinite,
            )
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
                BerLengthEncoding::Long { octets: lenoflen },
                content_start,
                ParsedBoundary::Definite {
                    end: content_start + len as usize,
                },
            )
        };
        let length_range = length_start..content_start;

        let node = BerNodeId(self.nodes.len());
        match (form, boundary) {
            (BerForm::Primitive, ParsedBoundary::Definite { end }) => {
                self.nodes.push(BerNode {
                    class,
                    number,
                    form,
                    tag_encoding,
                    length_encoding,
                    tag_range,
                    length_range,
                    content_range: content_start..end,
                    source_range: node_start..end,
                    end_of_contents_range: None,
                    children: Vec::new(),
                });
                self.cursor = end;
                Ok((node, None))
            }
            (BerForm::Constructed, ParsedBoundary::Definite { end }) => {
                self.nodes.push(BerNode {
                    class,
                    number,
                    form,
                    tag_encoding,
                    length_encoding,
                    tag_range,
                    length_range,
                    content_range: content_start..end,
                    source_range: node_start..end,
                    end_of_contents_range: None,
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
                    class,
                    number,
                    form,
                    tag_encoding,
                    length_encoding,
                    tag_range,
                    length_range,
                    content_range: content_start..content_start,
                    source_range: node_start..content_start,
                    end_of_contents_range: None,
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

    fn decode_tag(
        &mut self,
    ) -> Result<(BerTagClass, u32, BerForm, BerTagEncoding, Range<usize>), BerDecodeFailure> {
        let tag_start = self.cursor;
        let first = self.source[self.cursor];
        let class = match first & 0xc0 {
            0x00 => BerTagClass::Universal,
            0x40 => BerTagClass::Application,
            0x80 => BerTagClass::ContextSpecific,
            0xc0 => BerTagClass::Private,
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
            return Ok((
                class,
                short_number,
                form,
                BerTagEncoding::Short,
                tag_start..self.cursor,
            ));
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
        Ok((
            class,
            number,
            form,
            BerTagEncoding::Long {
                octets: self.cursor - tag_start - 1,
            },
            tag_start..self.cursor,
        ))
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
