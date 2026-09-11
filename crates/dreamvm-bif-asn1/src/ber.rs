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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe, TrapCompletion,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

use crate::ber_document::{BerDecodeFailure, BerDocument, BerForm};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::iolist::flatten_iolist;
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

/// Build the `exit({error, {asn1, {Reason, Pos}}})` exception OTP raises
/// from a decode error.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_exit(err: BerDecodeFailure) -> Exception {
    let reason_atom = Term::atom(
        err.reason()
            .otp_atom()
            .parse()
            .expect("static atom literal"),
    );
    let pos_int = Term::int(err.position() as i64);
    let reason_pos = Term::tuple(vec![reason_atom, pos_int]);
    let asn1_atom = Term::atom("asn1".parse().expect("static atom literal"));
    let inner = Term::tuple(vec![asn1_atom, reason_pos]);
    let error_atom = Term::atom("error".parse().expect("static atom literal"));
    let outer = Term::tuple(vec![error_atom, inner]);
    Exception::exit(outer)
}

/// Render a Term-free BER document into OTP's nested `{Tag, Value}` shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn render_document(document: &BerDocument) -> Term {
    let mut rendered = vec![None; document.nodes().len()];
    for (id, node) in document.nodes().rev() {
        let value = match node.form() {
            BerForm::Primitive => Term::binary(
                document
                    .content(id)
                    .expect("document node content range is valid")
                    .to_vec(),
            ),
            BerForm::Constructed => {
                let children = node
                    .children()
                    .iter()
                    .map(|child| {
                        rendered[child.index()]
                            .take()
                            .expect("preorder child is rendered before its parent")
                    })
                    .collect();
                vec_to_list(children)
            }
        };
        rendered[id.index()] = Some(Term::tuple(vec![
            Term::int(i64::from(node.otp_tag_uint())),
            value,
        ]));
    }
    rendered[document.root().index()]
        .take()
        .expect("document root is rendered")
}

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

/// BIF implementation of `asn1rt_nif:decode_ber_tlv/1`.
///
/// Decodes one BER TLV from the head of `bin_term` and returns
/// `{TLV, Rest}`. Accepts any `iolist()`/`binary()` input.
///
/// # Errors
///
/// Returns [`Err`] in two cases:
/// - `badarg` when the argument is not an `iolist()`/`binary()`.
/// - `exit({error, {asn1, {Reason, Pos}}})` when the input is a malformed
///   BER TLV. `Reason` is `invalid_tag`, `invalid_length`, `invalid_value`, or
///   `unknown`; `Pos` is the byte offset where decoding stopped.
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "decode_ber_tlv", arity = 1, cost = 10)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn decode_ber_tlv(bin_term: Term) -> Result<Term, Exception> {
    let bytes = match flatten_iolist(&bin_term) {
        Some(b) => b,
        // OTP: enif_inspect_iolist_as_binary false -> badarg (line 1266).
        None => return Err(Exception::badarg_no_interner()),
    };
    match BerDocument::decode(bytes) {
        Ok(document) => {
            let tlv = render_document(&document);
            let rest = document.rest().to_vec();
            Ok(Term::tuple(vec![tlv, Term::binary(rest)]))
        }
        Err(e) => Err(decode_exit(e)),
    }
}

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

/// BIF implementation of `asn1rt_nif:encode_ber_tlv/1`.
///
/// Encodes a `{TagUint, Value}` TLV term to a binary. Malformed input (a tag
/// that does not fit a `u32`, a value that is not a binary or list, or an
/// improper list) returns `{error, -1}` as a normal value rather than
/// raising, matching the OTP NIF contract.
///
/// # Errors
///
/// Never returns [`Err`]. Every rejection this NIF has is a normal `{error,
/// -1}` return value, so the `Result` exists only to fit the BIF signature.
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "encode_ber_tlv", arity = 1, cost = 10)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn encode_ber_tlv(tlv_term: Term) -> Result<Term, Exception> {
    match EncodePlan::build(tlv_term) {
        Ok(plan) => Ok(Term::binary(plan.emit())),
        Err(()) => Ok(encode_error_tuple()),
    }
}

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

/// Build the `{error, -1}` tuple the encode NIF returns on failure.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_error_tuple() -> Term {
    let error_atom = Term::atom("error".parse().expect("static atom literal"));
    Term::tuple(vec![error_atom, Term::int(-1)])
}

/// One validated TLV in preorder emission order.
///
/// Primitive payloads retain a cheap owned term handle so emission never keeps
/// references into the caller's tree while mutating the output buffer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct EncodeNode {
    tag: u32,
    content_len: usize,
    value: PlannedValue,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
enum PlannedValue {
    Primitive(Term),
    Constructed,
}

/// One heap-backed planning work item.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum PlanningFrame {
    Enter(Term),
    Accumulate { node_index: usize },
    Finish { node_index: usize },
}

/// A validated, sized preorder plan for one BER TLV tree.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct EncodePlan {
    nodes: Vec<EncodeNode>,
    encoded_len: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl EncodePlan {
    /// Validate and size a TLV tree without recursive Rust calls.
    ///
    /// `completed_len` carries a child's encoded size to its `Accumulate`
    /// frame. A constructed value's complete list spine is placed on the
    /// heap-backed stack before any child runs, as the former `iter_list`
    /// implementation did; reversing that new stack slice makes the children
    /// run left-to-right.
    fn build(root: Term) -> Result<Self, ()> {
        let mut nodes = Vec::with_capacity(32);
        let mut stack = Vec::with_capacity(32);
        stack.push(PlanningFrame::Enter(root));
        let mut completed_len: Option<usize> = None;

        while let Some(frame) = stack.pop() {
            match frame {
                PlanningFrame::Enter(tlv) => {
                    debug_assert!(
                        completed_len.is_none(),
                        "a completed child must be consumed by its parent"
                    );
                    let (tag, value) = split_tlv(&tlv)?;
                    match value.view() {
                        ReprView::Binary(bytes) => {
                            let content_len = bytes.len();
                            nodes.push(EncodeNode {
                                tag,
                                content_len,
                                value: PlannedValue::Primitive(value),
                            });
                            completed_len = Some(encoded_tlv_len(tag, content_len)?);
                        }
                        ReprView::Nil | ReprView::Cons(_, _) => {
                            let node_index = nodes.len();
                            nodes.push(EncodeNode {
                                tag,
                                content_len: 0,
                                value: PlannedValue::Constructed,
                            });
                            stack.push(PlanningFrame::Finish { node_index });
                            let children_start = stack.len();
                            let mut cursor = &value;
                            loop {
                                match cursor.view() {
                                    ReprView::Nil => break,
                                    ReprView::Cons(head, tail) => {
                                        stack.push(PlanningFrame::Enter(head.clone()));
                                        stack.push(PlanningFrame::Accumulate { node_index });
                                        cursor = tail;
                                    }
                                    _ => return Err(()),
                                }
                            }
                            stack[children_start..].reverse();
                        }
                        _ => return Err(()),
                    }
                }
                PlanningFrame::Accumulate { node_index } => {
                    let child_len = completed_len.take().ok_or(())?;
                    nodes[node_index].content_len = nodes[node_index]
                        .content_len
                        .checked_add(child_len)
                        .ok_or(())?;
                }
                PlanningFrame::Finish { node_index } => {
                    debug_assert!(
                        completed_len.is_none(),
                        "the final child must be accumulated before its parent finishes"
                    );
                    completed_len = Some(encoded_tlv_len(
                        nodes[node_index].tag,
                        nodes[node_index].content_len,
                    )?);
                }
            }
        }

        let encoded_len = completed_len.ok_or(())?;
        Ok(Self { nodes, encoded_len })
    }

    /// Emit the flat preorder plan without recursion or subtree scratch
    /// buffers. Constructed payloads need no explicit close marker in BER:
    /// their already-sized child frames immediately follow their header.
    fn emit(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len);
        for node in self.nodes {
            match node.value {
                PlannedValue::Primitive(value) => {
                    encode_tag(node.tag, 0, &mut out);
                    encode_length(node.content_len, &mut out);
                    let ReprView::Binary(bytes) = value.view() else {
                        unreachable!("planning retains only validated primitive binaries");
                    };
                    out.extend_from_slice(bytes);
                }
                PlannedValue::Constructed => {
                    encode_tag(node.tag, 0x20, &mut out);
                    encode_length(node.content_len, &mut out);
                }
            }
        }
        debug_assert_eq!(out.len(), self.encoded_len);
        out
    }
}

/// Split and validate one `{TagUint, Value}` TLV header.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn split_tlv(tlv: &Term) -> Result<(u32, Term), ()> {
    let (tag_term, value_term) = match tlv.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (&elems[0], &elems[1]),
        _ => return Err(()),
    };
    // OTP's `ber_encode_tag` reads the tag with `enif_get_uint`, which
    // rejects any term that does not fit an `unsigned int` (0..=u32::MAX).
    // A negative tag, or one above u32::MAX, returns ASN1_ERROR -> {error,-1}.
    // OTP source: `ber_encode_tag`, lines 1102-1106.
    let tag_uint = match tag_term.view() {
        ReprView::Int(n) if (0..=u32::MAX as i64).contains(&n) => n as u32,
        _ => return Err(()),
    };
    Ok((tag_uint, value_term.clone()))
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

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

/// Collect a proper Erlang list term into a `Vec<Term>`. Returns `Err(())`
/// for an improper list (malformed encode input).
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
fn iter_list(list: &Term) -> Result<Vec<Term>, ()> {
    let mut result = Vec::new();
    let mut node = list;
    loop {
        match node.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                result.push(cell_h.clone());
                node = cell_t;
            }
            _ => return Err(()),
        }
    }
    Ok(result)
}

/// Build a proper Erlang list from a `Vec<Term>`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn vec_to_list(items: Vec<Term>) -> Term {
    let mut list = Term::nil();
    for item in items.into_iter().rev() {
        list = Term::cons(item, list);
    }
    list
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprOwned;
    use proptest::prelude::*;

    // -----------------------------------------------------------------------
    // DER test vectors
    //
    // All decode/roundtrip vectors are verified against OTP 29.0.5
    // `asn1rt_nif:decode_ber_tlv/1` and `asn1rt_nif:encode_ber_tlv/1` and
    // committed to the oracle TOML. See `tests/oracles/asn1_ber_oracle.toml`.
    // -----------------------------------------------------------------------

    /// Helper: extract `{Tag, Value, Rest}` from a `{TLV, Rest}` decode result.
    fn unwrap_decode(result: Term) -> (Term, Term, Term) {
        let outer = match result.into_repr_owned() {
            ReprOwned::Tuple(e) => e,
            _ => panic!("expected outer {{TLV, Rest}} tuple"),
        };
        assert_eq!(outer.len(), 2);
        let tlv_elems = match outer[0].view() {
            ReprView::Tuple(e) => e.to_vec(),
            _ => panic!("expected {{Tag, Value}} TLV"),
        };
        assert_eq!(tlv_elems.len(), 2);
        (tlv_elems[0].clone(), tlv_elems[1].clone(), outer[1].clone())
    }

    /// UNIVERSAL PRIMITIVE INTEGER zero.
    /// OTP: `decode_ber_tlv_inner(<<2,1,0>>)` -> `{{2,<<0>>},<<>>}`.
    #[test]
    fn decode_integer_zero() {
        let input = Term::binary(vec![0x02, 0x01, 0x00]);
        let result = decode_ber_tlv_inner(input).expect("decode INTEGER zero");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term::int(2), "UNIVERSAL INTEGER tag = 2");
        assert!(matches!(value.view(), ReprView::Binary(b) if b == [0x00u8]));
        assert!(matches!(rest.view(), ReprView::Binary(b) if b.is_empty()));
    }

    /// UNIVERSAL CONSTRUCTED SEQUENCE containing two INTEGERs.
    /// OTP: `decode_ber_tlv_inner(<<48,6,2,1,1,2,1,2>>)` -> `{{16,[{2,<<1>>},{2,<<2>>}]},<<>>}`.
    #[test]
    fn decode_sequence_two_ints() {
        let input = Term::binary(vec![0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02]);
        let result = decode_ber_tlv_inner(input).expect("decode SEQUENCE");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term::int(16), "SEQUENCE tag = 16");
        assert!(matches!(rest.view(), ReprView::Binary(b) if b.is_empty()));
        let children = iter_list(&value).expect("value must be a list");
        assert_eq!(children.len(), 2);
    }

    /// iolist input is accepted (F-0007).
    /// OTP: `decode_ber_tlv_inner([2,1,[0]])` -> `{{2,<<0>>},<<>>}`.
    #[test]
    fn decode_accepts_iolist() {
        // Build [2, 1, [0]] -- a nested iolist equivalent to <<2,1,0>>.
        let inner = cons(Term::int(0), Term::nil()); // [0]
        let list = cons(Term::int(2), cons(Term::int(1), cons(inner, Term::nil())));
        let result = decode_ber_tlv_inner(list).expect("decode iolist");
        let (tag, value, _) = unwrap_decode(result);
        assert_eq!(tag, Term::int(2));
        assert!(matches!(value.view(), ReprView::Binary(b) if b == [0x00u8]));
    }

    fn cons(head: Term, tail: Term) -> Term {
        Term::cons(head, tail)
    }

    #[derive(Clone, Debug)]
    enum EncodeTree {
        Primitive { tag: u32, bytes: Vec<u8> },
        Constructed { tag: u32, children: Vec<Self> },
    }

    fn tag_strategy() -> impl Strategy<Value = u32> {
        prop_oneof![
            Just(0),
            Just(30),
            Just(31),
            Just(127),
            Just(128),
            Just(16_383),
            Just(16_384),
            Just(65_535),
            Just(u32::MAX),
            any::<u32>(),
        ]
    }

    fn encode_tree_strategy() -> impl Strategy<Value = EncodeTree> {
        (tag_strategy(), prop::collection::vec(any::<u8>(), 0..260))
            .prop_map(|(tag, bytes)| EncodeTree::Primitive { tag, bytes })
            .prop_recursive(8, 512, 6, |inner| {
                (tag_strategy(), prop::collection::vec(inner, 0..6))
                    .prop_map(|(tag, children)| EncodeTree::Constructed { tag, children })
            })
    }

    fn encode_tree_term(tree: EncodeTree) -> Term {
        match tree {
            EncodeTree::Primitive { tag, bytes } => {
                Term::tuple(vec![Term::int(i64::from(tag)), Term::binary(bytes)])
            }
            EncodeTree::Constructed { tag, children } => Term::tuple(vec![
                Term::int(i64::from(tag)),
                vec_to_list(children.into_iter().map(encode_tree_term).collect()),
            ]),
        }
    }

    /// The encoder that preceded `EncodePlan`, retained only as a bounded
    /// test oracle. It recursively builds one scratch `Vec` per constructed
    /// node and therefore must not be used for the deep-nesting regression.
    fn legacy_encode(tlv: &Term) -> Result<Vec<u8>, ()> {
        let mut out = Vec::with_capacity(64);
        legacy_encode_tlv_into(tlv, &mut out)?;
        Ok(out)
    }

    fn legacy_encode_tlv_into(tlv: &Term, out: &mut Vec<u8>) -> Result<(), ()> {
        let (tag_term, value_term) = match tlv.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => (&elems[0], &elems[1]),
            _ => return Err(()),
        };
        let tag_uint = match tag_term.view() {
            ReprView::Int(n) if (0..=u32::MAX as i64).contains(&n) => n as u32,
            _ => return Err(()),
        };

        let mut content = Vec::new();
        let form = match value_term.view() {
            ReprView::Binary(bytes) => {
                content.extend_from_slice(bytes);
                0
            }
            ReprView::Nil => 0x20,
            ReprView::Cons(_, _) => {
                for child in iter_list(value_term)? {
                    legacy_encode_tlv_into(&child, &mut content)?;
                }
                0x20
            }
            _ => return Err(()),
        };

        let class_bits = ((tag_uint & 0x3_0000) >> 10) as u8;
        let tag_num = tag_uint & 0xFFFF;
        let head_byte = form | class_bits;
        if tag_num <= 30 {
            out.push(head_byte | tag_num as u8);
        } else {
            out.push(head_byte | 0x1F);
            let mut remaining = tag_num;
            let mut segments = vec![(remaining & 0x7F) as u8];
            remaining >>= 7;
            while remaining > 0 {
                segments.push(((remaining & 0x7F) | 0x80) as u8);
                remaining >>= 7;
            }
            segments.reverse();
            out.extend_from_slice(&segments);
        }

        legacy_encode_length(content.len(), out);
        out.extend_from_slice(&content);
        Ok(())
    }

    fn legacy_encode_length(len: usize, out: &mut Vec<u8>) {
        if len < 128 {
            out.push(len as u8);
        } else {
            let mut remaining = len;
            let mut bytes = Vec::new();
            while remaining > 0 {
                bytes.push((remaining & 0xFF) as u8);
                remaining >>= 8;
            }
            out.push(bytes.len() as u8 | 0x80);
            bytes.reverse();
            out.extend_from_slice(&bytes);
        }
    }

    proptest! {
        /// The iterative planner/emitter remains byte-for-byte identical to
        /// the former encoder across primitive and constructed TLV trees.
        #[test]
        fn iterative_encode_matches_former_algorithm(tree in encode_tree_strategy()) {
            let tlv = encode_tree_term(tree);
            let expected = legacy_encode(&tlv);
            let actual = EncodePlan::build(tlv).map(EncodePlan::emit);
            prop_assert_eq!(actual, expected);
        }
    }

    #[test]
    fn iterative_encode_matches_former_errors() {
        let invalid_child = Term::tuple(vec![Term::int(2), Term::int(1)]);
        let malformed = [
            Term::atom("not_a_tlv".parse().expect("static atom")),
            Term::tuple(vec![Term::int(2)]),
            Term::tuple(vec![Term::int(-1), Term::binary(Vec::new())]),
            Term::tuple(vec![Term::int(2), Term::int(1)]),
            Term::tuple(vec![
                Term::int(16),
                Term::cons(invalid_child.clone(), Term::nil()),
            ]),
            Term::tuple(vec![
                Term::int(16),
                Term::cons(
                    invalid_child,
                    Term::atom("improper".parse().expect("static atom")),
                ),
            ]),
        ];

        for tlv in malformed {
            assert_eq!(
                EncodePlan::build(tlv.clone()).map(EncodePlan::emit),
                legacy_encode(&tlv)
            );
        }
    }

    #[test]
    fn encode_deep_constructed_tree_does_not_use_the_rust_stack() {
        const DEPTH: usize = 20_000;
        std::thread::Builder::new()
            .name("asn1-iterative-encode".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut tlv = Term::tuple(vec![Term::int(2), Term::binary(vec![1])]);
                let mut expected_len = 3;
                for _ in 0..DEPTH {
                    tlv = Term::tuple(vec![Term::int(16), Term::cons(tlv, Term::nil())]);
                    expected_len += 1 + encoded_length_len(expected_len);
                }

                let plan = EncodePlan::build(tlv).expect("deep tree must plan");
                assert_eq!(plan.nodes.len(), DEPTH + 1);
                assert_eq!(plan.encoded_len, expected_len);
                let encoded = plan.emit();
                assert_eq!(encoded.len(), expected_len);
                assert_eq!(encoded.first(), Some(&0x30));
                assert_eq!(&encoded[encoded.len() - 3..], &[0x02, 0x01, 0x01]);
            })
            .expect("spawn deep encoder test")
            .join()
            .expect("iterative encoder must not overflow or panic");
    }

    /// Roundtrip: decode then re-encode must be byte-equal.
    #[test]
    fn roundtrip_sequence_large_int() {
        let original: Vec<u8> = vec![0x30, 0x05, 0x02, 0x03, 0x00, 0xFF, 0xE1];
        let decoded =
            decode_ber_tlv_inner(Term::binary(original.clone())).expect("decode for roundtrip");
        let tlv = match decoded.view() {
            ReprView::Tuple(e) => e[0].clone(),
            _ => panic!("expected {{TLV, Rest}}"),
        };
        let re_encoded = encode_ber_tlv_inner(tlv).expect("encode for roundtrip");
        assert!(matches!(re_encoded.view(), ReprView::Binary(b) if b == original.as_slice()));
    }

    /// Trailing bytes are returned as the rest binary.
    #[test]
    fn decode_with_trailing_bytes() {
        let input = Term::binary(vec![0x02, 0x01, 0x07, 0xDE, 0xAD]);
        let result = decode_ber_tlv_inner(input).expect("decode with trailing");
        let (_, _, rest) = unwrap_decode(result);
        assert!(matches!(rest.view(), ReprView::Binary(b) if b == [0xDEu8, 0xAD]));
    }

    /// Truncated input returns the OTP exit shape with position (F-0005).
    /// OTP: `decode_ber_tlv_inner(<<2>>)` -> `exit({error,{asn1,{invalid_value,0}}})`.
    #[test]
    fn decode_truncated_carries_position() {
        let input = Term::binary(vec![0x02]);
        let err = decode_ber_tlv_inner(input).expect_err("truncated must error");
        let reason = exit_reason(&err);
        // {error, {asn1, {invalid_value, 0}}}
        assert_error_asn1_reason_pos(&reason, "invalid_value", 0);
    }

    /// Length-overrun error reports the position of the length byte (F-0005).
    /// OTP: `decode_ber_tlv_inner(<<2,5,0>>)` -> `exit({error,{asn1,{invalid_value,1}}})`.
    #[test]
    fn decode_length_overrun_position() {
        let input = Term::binary(vec![0x02, 0x05, 0x00]);
        let err = decode_ber_tlv_inner(input).expect_err("length overrun must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_value", 1);
    }

    /// Indefinite-length on a primitive errors with invalid_length at pos 2.
    /// OTP: `decode_ber_tlv_inner(<<2,16#80,0,0>>)` -> `exit({error,{asn1,{invalid_length,2}}})`.
    #[test]
    fn decode_indefinite_primitive_position() {
        let input = Term::binary(vec![0x02, 0x80, 0x00, 0x00]);
        let err = decode_ber_tlv_inner(input).expect_err("indefinite primitive must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_length", 2);
    }

    /// Bad long-form tag errors with invalid_tag at pos 2.
    /// OTP: `decode_ber_tlv_inner(<<16#1F,16#FF,16#FF,16#FF>>)` ->
    ///   `exit({error,{asn1,{invalid_tag,2}}})`.
    #[test]
    fn decode_bad_long_tag_position() {
        let input = Term::binary(vec![0x1F, 0xFF, 0xFF, 0xFF]);
        let err = decode_ber_tlv_inner(input).expect_err("bad long tag must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_tag", 2);
    }

    /// Long length-of-length overflow reports invalid_length at pos 6.
    /// OTP: `decode_ber_tlv_inner(<<2,16#88,255,255,255,255,255,255,255,255>>)` ->
    ///   `exit({error,{asn1,{invalid_length,6}}})`.
    #[test]
    fn decode_lenoflen_overflow_position() {
        let input = Term::binary(vec![
            0x02, 0x88, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        let err = decode_ber_tlv_inner(input).expect_err("lenoflen overflow must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_length", 6);
    }

    /// Recursion-bound nesting preserves OTP's exact `unknown` failure.
    ///
    /// OTP's stack-depth guard returns a bare `ASN1_ERROR` (-1), which
    /// `make_ber_error_term` maps to `unknown`. Observed against OTP 29.0.5:
    /// 512 or more nested `<<16#A0,16#80,...>>` indefinite wrappers yield
    /// `exit({error,{asn1,{unknown,1025}}})` on the pinned x86_64 toolchain.
    #[test]
    fn decode_deep_nesting_preserves_unknown_reason_and_position() {
        // 2048 nested indefinite-length constructed wrappers, never terminated.
        let mut bytes = Vec::with_capacity(4096);
        for _ in 0..2048 {
            bytes.insert(0, 0x80);
            bytes.insert(0, 0xA0);
        }
        let err = decode_ber_tlv_inner(Term::binary(bytes)).expect_err("deep nesting must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "unknown", 1025);
    }

    /// A tag integer above `u32::MAX` is rejected with `{error, -1}`, matching
    /// OTP's `enif_get_uint` in `ber_encode_tag`.
    ///
    /// OTP 29.0.5: `encode_ber_tlv({4294967296, <<>>})` -> `{error,-1}`;
    /// `encode_ber_tlv({4294967295, <<>>})` -> `<<223,131,255,127,0>>`.
    #[test]
    fn encode_oversized_tag_returns_error_tuple() {
        // 2^32 is one past u32::MAX -> OTP rejects.
        let tlv = Term::tuple(vec![Term::int(4_294_967_296), Term::binary(Vec::new())]);
        let result = encode_ber_tlv_inner(tlv).expect("encode must return a value");
        match result.into_repr_owned() {
            ReprOwned::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[0], Term::atom("error".parse().unwrap()));
                assert_eq!(e[1], Term::int(-1));
            }
            other => panic!("expected {{error, -1}} for oversized tag, got {other:?}"),
        }
    }

    /// The maximum `u32` tag (`4294967295`) still encodes; the boundary is
    /// exact. OTP 29.0.5: `encode_ber_tlv({4294967295, <<>>})` ->
    /// `<<223,131,255,127,0>>`.
    #[test]
    fn encode_max_u32_tag_succeeds() {
        let tlv = Term::tuple(vec![Term::int(4_294_967_295), Term::binary(Vec::new())]);
        let result = encode_ber_tlv_inner(tlv).expect("encode must succeed at u32::MAX tag");
        match result.view() {
            ReprView::Binary(b) => assert_eq!(b, [223, 131, 255, 127, 0]),
            other => panic!("expected binary, got {other:?}"),
        }
    }

    /// `encode_ber_tlv` on malformed input returns `{error, -1}`, not an
    /// exception (F-0006).
    /// OTP: `encode_ber_tlv_inner(foo)` -> `{error,-1}` (a value).
    #[test]
    fn encode_invalid_returns_error_tuple() {
        let result = encode_ber_tlv_inner(Term::atom("foo".parse().expect("static atom")))
            .expect("encode must return a value, not raise");
        match result.into_repr_owned() {
            ReprOwned::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[0], Term::atom("error".parse().unwrap()));
                assert_eq!(e[1], Term::int(-1));
            }
            other => panic!("expected {{error, -1}}, got {other:?}"),
        }
    }

    /// `encode_ber_tlv_inner({2, 1})` (value is a bare int, not binary/list) also
    /// returns `{error, -1}`.
    /// OTP: `encode_ber_tlv_inner({2,1})` -> `{error,-1}`.
    #[test]
    fn encode_bad_value_returns_error_tuple() {
        let tlv = Term::tuple(vec![Term::int(2), Term::int(1)]);
        let result = encode_ber_tlv_inner(tlv).expect("encode must return a value");
        match result.into_repr_owned() {
            ReprOwned::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[1], Term::int(-1));
            }
            other => panic!("expected {{error, -1}}, got {other:?}"),
        }
    }

    // --- exit-term inspection helpers ------------------------------------

    /// Extract the reason term from an exit exception.
    fn exit_reason(exc: &Exception) -> Term {
        exc.value.clone()
    }

    /// Assert the reason is `{error, {asn1, {ReasonAtom, Pos}}}`.
    fn assert_error_asn1_reason_pos(reason: &Term, expected_reason: &str, expected_pos: i64) {
        let outer = match reason.view() {
            ReprView::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{error, _}}, got {other:?}"),
        };
        assert_eq!(outer[0], Term::atom("error".parse().unwrap()));
        let asn1_tuple = match outer[1].view() {
            ReprView::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{asn1, _}}, got {other:?}"),
        };
        assert_eq!(asn1_tuple[0], Term::atom("asn1".parse().unwrap()));
        let reason_pos = match asn1_tuple[1].view() {
            ReprView::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{Reason, Pos}}, got {other:?}"),
        };
        assert_eq!(
            reason_pos[0],
            Term::atom(expected_reason.parse().unwrap()),
            "reason atom mismatch"
        );
        assert_eq!(
            reason_pos[1],
            Term::int(expected_pos),
            "error position mismatch"
        );
    }
}
