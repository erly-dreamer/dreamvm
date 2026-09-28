//! BER TLV codec: the `decode_ber_tlv` and `encode_ber_tlv` BIF bodies.
//!
//! # OTP term shape contract
//!
//! This module produces and consumes the exact term shape OTP's `asn1rt_nif`
//! uses.
//!
//! ## Tag encoding (decode output / encode input)
//!
//! OTP packs the ASN.1 class bits and tag number into a single unsigned
//! integer. For a one-byte tag (tag number 0..30):
//!
//! ```text
//!   tag_uint = ((byte & 0xC0) << 10) | (byte & 0x1F)
//! ```
//!
//! Class bits 7-6 of the first byte shift left 10 to sit at positions 17-16
//! of the uint. Tag-number bits 4-0 fill the lower 5 bits. The
//! constructed/primitive form bit (byte bit 5) is not stored in the tag uint;
//! it governs whether the value term is a list (constructed) or binary
//! (primitive).
//!
//! ## Value encoding (decode output / encode input)
//!
//! - A primitive element's value is a binary.
//! - A constructed element's value is a proper list of nested
//!   `{TagUint, Value}` tuples.
//!
//! ## `decode_ber_tlv/1` return
//!
//! Returns `{TLV, RestBinary}` where `TLV = {TagUint, Value}`.
//!
//! On error, OTP raises `exit({error, {asn1, {Reason, Pos}}})`. `Reason` is
//! `invalid_tag`, `invalid_length`, `invalid_value`, or `unknown`;
//! `Pos` is the byte offset of the cursor when the error was detected.
//!
//! ## `encode_ber_tlv/1` input
//!
//! Takes a single `{TagUint, Value}` term. The exported function is the NIF
//! itself, so on malformed input it returns `{error, -1}` as a normal value,
//! not an exception.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeCall,
    NativeCallInstallRejection, NativeOutcome, TermRef, TermRefListVisit, TermRefWalkControl,
    TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, TrapCompletion,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

use crate::ber_document::{BerDecodeFailure, BerDocument, BerForm};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::iolist::{SelectedIolistFailure, flatten_iolist_ref};

// ---------------------------------------------------------------------------
// Decode error model
//
// OTP threads a single integer error code (`ASN1_*_ERROR`) plus the cursor
// position (`ib_index`) up the call stack. `make_ber_error_term` maps the
// code to a reason atom and pairs it with the position. DREAM mirrors this:
// `DecodeError` carries the reason atom name and the byte position, and the
// public entry point builds the final exit term.
//
// OTP source: error codes lines 33-37; `make_ber_error_term` lines 1233-1257;
// Erlang wrapper `asn1rt_nif.erl:97-103`.
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn build_document<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    document: &BerDocument,
) -> Result<dreamvm_bif_traits::NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut rendered = Vec::new();
    rendered
        .try_reserve_exact(document.nodes().len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    rendered.resize_with(document.nodes().len(), || None);
    for (id, node) in document.nodes().rev() {
        let value = match node.form() {
            BerForm::Primitive => builder.binary(selected_copy_bytes(
                document
                    .content(id)
                    .expect("document node content range is valid"),
            )?)?,
            BerForm::Constructed => {
                let mut list = builder.nil()?;
                for child in node.children().iter().rev() {
                    let child = rendered[child.index()]
                        .take()
                        .expect("preorder child is rendered before its parent");
                    list = builder.cons(child, list)?;
                }
                list
            }
        };
        let tag = builder.small(i64::from(node.otp_tag_uint()))?;
        rendered[id.index()] = Some(builder.tuple(&[tag, value])?);
    }
    Ok(rendered[document.root().index()]
        .take()
        .expect("document root is rendered"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, RegionSetTermBuildRejection> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_terminal_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(RegionSetTermBuildRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        NativeCallInstallRejection::Build(_)
        | NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected prepublication build leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_access_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: BifArgAccessRejection,
) -> NativeOutcome<'call> {
    let exception = match failure {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected lexical projection leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_iolist_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: SelectedIolistFailure,
) -> NativeOutcome<'call> {
    let exception = match failure {
        SelectedIolistFailure::Invalid => ExceptionSpec::Badarg,
        SelectedIolistFailure::Allocation
        | SelectedIolistFailure::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        SelectedIolistFailure::Projection(_) => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("an iolist projection failure leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BerDecodeFailureRecipe(BerDecodeFailure);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for BerDecodeFailureRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let failure = self.0;
        let position = i64::try_from(failure.position())
            .map_err(|_| ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false))?;
        context.raise_term(Class::Exit, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(
                failure
                    .reason()
                    .otp_atom()
                    .parse()
                    .expect("static ASN.1 error atom"),
            )?;
            let position = builder.small(position)?;
            let reason_position = builder.tuple(&[reason, position])?;
            let asn1 = builder.atom("asn1".parse().expect("static ASN.1 atom"))?;
            let inner = builder.tuple(&[asn1, reason_position])?;
            let error = builder.atom("error".parse().expect("static error atom"))?;
            let outer = builder.tuple(&[error, inner])?;
            builder.select_result(outer)
        })
    }
}

// ---------------------------------------------------------------------------
// Public decode entrypoint
// ---------------------------------------------------------------------------

/// Selected lexical `asn1rt_nif:decode_ber_tlv/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "decode_ber_tlv", arity = 1, cost = 10)]
pub fn decode_ber_tlv_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let bytes = match args.with_term_ref(0, flatten_iolist_ref) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(failure)) => return selected_iolist_failure(call, failure),
        Err(failure) => return selected_access_failure(call, failure),
    };
    let document = match BerDocument::decode(bytes) {
        Ok(document) => document,
        Err(failure) => {
            return NativeOutcome::TrapFuture(Box::pin(async move {
                TrapCompletion::Resume(Box::new(BerDecodeFailureRecipe(failure)))
            }));
        }
    };
    let rest = match selected_copy_bytes(document.rest()) {
        Ok(rest) => rest,
        Err(failure) => {
            return selected_terminal_failure(call, NativeCallInstallRejection::Build(failure));
        }
    };
    call.return_built(args, &[], move |builder| {
        let tlv = build_document(builder, &document)?;
        let rest = builder.binary(rest)?;
        let result = builder.tuple(&[tlv, rest])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_terminal_failure(call, failure))
}

// ---------------------------------------------------------------------------
// Encode
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedEncodeFailure {
    Invalid,
    Projection(RegionSetTermProjectionRejection),
    Allocation,
    Capacity,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEncodeNode {
    tag: u32,
    content_len: usize,
    value: SelectedPlannedValue,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedPlannedValue {
    Primitive(Vec<u8>),
    Constructed,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEncodePlan {
    nodes: Vec<SelectedEncodeNode>,
    encoded_len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedEncodePlan {
    fn build(root: TermRef<'_>) -> Result<Self, SelectedEncodeFailure> {
        let mut nodes = Vec::new();
        let mut open = Vec::new();
        let mut encoded_len = None;
        let mut failure = None;
        let visit = root
            .walk_selected(|event| {
                if failure.is_some() {
                    return TermRefWalkControl::Stop;
                }
                match event {
                    TermRefWalkEvent::Enter {
                        edge: TermRefWalkEdge::Root | TermRefWalkEdge::ListHead,
                        value,
                    } => {
                        let tag = match selected_tlv_tag(value) {
                            Ok(tag) => tag,
                            Err(error) => {
                                failure = Some(error);
                                return TermRefWalkControl::Stop;
                            }
                        };
                        if nodes.try_reserve(1).is_err() || open.try_reserve(1).is_err() {
                            failure = Some(SelectedEncodeFailure::Allocation);
                            return TermRefWalkControl::Stop;
                        }
                        let index = nodes.len();
                        nodes.push(SelectedEncodeNode {
                            tag,
                            content_len: 0,
                            value: SelectedPlannedValue::Constructed,
                        });
                        open.push(index);
                        TermRefWalkControl::TupleElement { index: 1 }
                    }
                    TermRefWalkEvent::Enter {
                        edge: TermRefWalkEdge::TupleElement { index: 1 },
                        value,
                    } => {
                        let Some(&node_index) = open.last() else {
                            failure = Some(SelectedEncodeFailure::Invalid);
                            return TermRefWalkControl::Stop;
                        };
                        match value.as_binary_bytes() {
                            Ok(Some(bytes)) => {
                                nodes[node_index].content_len = bytes.len();
                                nodes[node_index].value = SelectedPlannedValue::Primitive(bytes);
                                TermRefWalkControl::Skip
                            }
                            Ok(None) if value.is_nil() => TermRefWalkControl::Skip,
                            Ok(None) => {
                                let spine = match value.visit_list(usize::MAX, |_| true) {
                                    Ok(spine) => spine,
                                    Err(error) => {
                                        failure = Some(SelectedEncodeFailure::Projection(error));
                                        return TermRefWalkControl::Stop;
                                    }
                                };
                                match spine {
                                    TermRefListVisit::Proper { .. } => TermRefWalkControl::ListCell,
                                    TermRefListVisit::Improper { .. }
                                    | TermRefListVisit::Stopped { .. }
                                    | TermRefListVisit::Cycle { .. } => {
                                        failure = Some(SelectedEncodeFailure::Invalid);
                                        TermRefWalkControl::Stop
                                    }
                                    TermRefListVisit::Limit { .. } => {
                                        failure = Some(SelectedEncodeFailure::Capacity);
                                        TermRefWalkControl::Stop
                                    }
                                }
                            }
                            Err(error) => {
                                failure = Some(SelectedEncodeFailure::Projection(error));
                                TermRefWalkControl::Stop
                            }
                        }
                    }
                    TermRefWalkEvent::Enter {
                        edge: TermRefWalkEdge::ListTail,
                        value,
                    } if value.is_nil() => TermRefWalkControl::Skip,
                    TermRefWalkEvent::Enter {
                        edge: TermRefWalkEdge::ListTail,
                        value,
                    } => match value.with_cons(|_, _| ()) {
                        Ok(Some(())) => TermRefWalkControl::ListCell,
                        Ok(None) => {
                            failure = Some(SelectedEncodeFailure::Invalid);
                            TermRefWalkControl::Stop
                        }
                        Err(error) => {
                            failure = Some(SelectedEncodeFailure::Projection(error));
                            TermRefWalkControl::Stop
                        }
                    },
                    TermRefWalkEvent::Leave {
                        edge: TermRefWalkEdge::Root | TermRefWalkEdge::ListHead,
                    } => {
                        let Some(node_index) = open.pop() else {
                            failure = Some(SelectedEncodeFailure::Invalid);
                            return TermRefWalkControl::Stop;
                        };
                        let node = &nodes[node_index];
                        let node_len = match encoded_tlv_len(node.tag, node.content_len) {
                            Ok(length) => length,
                            Err(()) => {
                                failure = Some(SelectedEncodeFailure::Capacity);
                                return TermRefWalkControl::Stop;
                            }
                        };
                        if let Some(&parent_index) = open.last() {
                            let Some(content_len) =
                                nodes[parent_index].content_len.checked_add(node_len)
                            else {
                                failure = Some(SelectedEncodeFailure::Capacity);
                                return TermRefWalkControl::Stop;
                            };
                            nodes[parent_index].content_len = content_len;
                        } else {
                            encoded_len = Some(node_len);
                        }
                        TermRefWalkControl::Skip
                    }
                    TermRefWalkEvent::Leave { .. } => TermRefWalkControl::Skip,
                    TermRefWalkEvent::Enter { .. } => {
                        failure = Some(SelectedEncodeFailure::Invalid);
                        TermRefWalkControl::Stop
                    }
                }
            })
            .map_err(SelectedEncodeFailure::Projection)?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            TermRefWalkVisit::Complete { .. } if open.is_empty() => Ok(Self {
                nodes,
                encoded_len: encoded_len.ok_or(SelectedEncodeFailure::Invalid)?,
            }),
            TermRefWalkVisit::Complete { .. } | TermRefWalkVisit::Stopped { .. } => {
                Err(SelectedEncodeFailure::Invalid)
            }
            TermRefWalkVisit::Cycle { .. } => Err(SelectedEncodeFailure::Invalid),
        }
    }

    fn emit(self) -> Result<Vec<u8>, SelectedEncodeFailure> {
        let mut out = Vec::new();
        out.try_reserve_exact(self.encoded_len)
            .map_err(|_| SelectedEncodeFailure::Allocation)?;
        for node in self.nodes {
            match node.value {
                SelectedPlannedValue::Primitive(bytes) => {
                    encode_tag(node.tag, 0, &mut out);
                    encode_length(node.content_len, &mut out);
                    out.extend_from_slice(&bytes);
                }
                SelectedPlannedValue::Constructed => {
                    encode_tag(node.tag, 0x20, &mut out);
                    encode_length(node.content_len, &mut out);
                }
            }
        }
        debug_assert_eq!(out.len(), self.encoded_len);
        Ok(out)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tlv_tag(tlv: TermRef<'_>) -> Result<u32, SelectedEncodeFailure> {
    let arity = tlv
        .tuple_arity()
        .map_err(SelectedEncodeFailure::Projection)?;
    if arity != Some(2) {
        return Err(SelectedEncodeFailure::Invalid);
    }
    tlv.with_tuple_element(0, |tag| {
        tag.as_small()
            .and_then(|tag| u32::try_from(tag).ok())
            .ok_or(SelectedEncodeFailure::Invalid)
    })
    .map_err(SelectedEncodeFailure::Projection)?
    .ok_or(SelectedEncodeFailure::Invalid)?
}

/// Selected lexical `asn1rt_nif:encode_ber_tlv/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "encode_ber_tlv", arity = 1, cost = 10)]
pub fn encode_ber_tlv_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let plan = match args.with_term_ref(0, SelectedEncodePlan::build) {
        Ok(Ok(plan)) => plan,
        Ok(Err(SelectedEncodeFailure::Invalid)) => {
            return selected_encode_error(call, args);
        }
        Ok(Err(SelectedEncodeFailure::Allocation | SelectedEncodeFailure::Capacity)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a lexical encode failure leaves the exception terminal available");
        }
        Ok(Err(SelectedEncodeFailure::Projection(
            RegionSetTermProjectionRejection::Allocation,
        ))) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a lexical encode failure leaves the exception terminal available");
        }
        Ok(Err(SelectedEncodeFailure::Projection(_))) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a lexical encode failure leaves the exception terminal available");
        }
        Err(failure) => return selected_access_failure(call, failure),
    };
    match plan.emit() {
        Ok(bytes) => call
            .return_binary(args, bytes)
            .unwrap_or_else(|failure| selected_terminal_failure(call, failure)),
        Err(SelectedEncodeFailure::Allocation | SelectedEncodeFailure::Capacity) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("encode emission has not installed a terminal"),
        Err(SelectedEncodeFailure::Invalid | SelectedEncodeFailure::Projection(_)) => call
            .raise(ExceptionSpec::RustPanic)
            .expect("validated encode emission has not installed a terminal"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_encode_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom("error".parse().expect("static error atom"))?;
        let code = builder.small(-1)?;
        let result = builder.tuple(&[error, code])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_terminal_failure(call, failure))
}

/// Total encoded size for one already-sized TLV.
fn encoded_tlv_len(tag: u32, content_len: usize) -> Result<usize, ()> {
    encoded_tag_len(tag)
        .checked_add(encoded_length_len(content_len))
        .and_then(|header_len| header_len.checked_add(content_len))
        .ok_or(())
}

fn encoded_tag_len(tag: u32) -> usize {
    let tag_num = tag & 0xFFFF;
    if tag_num <= 30 {
        1
    } else {
        2 + (u32::BITS - tag_num.leading_zeros() - 1) as usize / 7
    }
}

fn encoded_length_len(len: usize) -> usize {
    if len < 128 {
        1
    } else {
        1 + (usize::BITS - len.leading_zeros()).div_ceil(8) as usize
    }
}

/// Encode a BER tag without a temporary segment vector.
fn encode_tag(tag_uint: u32, form: u8, out: &mut Vec<u8>) {
    // Encode tag. OTP source: `ber_encode_tag`, lines 1102-1135.
    //   head_tag = form | ((class_tag_no & 0x30000) >> 10)
    //   tag_num  = class_tag_no & 0xFFFF
    let class_bits = ((tag_uint & 0x3_0000) >> 10) as u8;
    let tag_num = tag_uint & 0xFFFF;
    let head_byte = form | class_bits;

    if tag_num <= 30 {
        out.push(head_byte | (tag_num as u8));
    } else {
        // Long-form tag. OTP lines 1116-1133.
        out.push(head_byte | 0x1F);
        let mut shift = (u32::BITS - tag_num.leading_zeros() - 1) / 7 * 7;
        while shift > 0 {
            out.push((((tag_num >> shift) & 0x7F) as u8) | 0x80);
            shift -= 7;
        }
        out.push((tag_num & 0x7F) as u8);
    }
}

/// Encode a BER length field without a temporary byte vector.
fn encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else {
        let byte_count = (usize::BITS - len.leading_zeros()).div_ceil(8);
        out.push(byte_count as u8 | 0x80);
        for index in (0..byte_count).rev() {
            out.push((len >> (index * 8)) as u8);
        }
    }
}
