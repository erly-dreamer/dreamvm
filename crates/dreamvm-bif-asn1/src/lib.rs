//! BER/DER TLV encode and decode, plus PER bit-stream packing, for the
//! `asn1rt_nif` BIF surface that OTP's `:public_key` and `:ssl` applications
//! rely on.
//!
//! DREAM provides the three functions that OTP ships as the `asn1rt_nif`
//! NIF, implemented here as in-process BIFs with no native code:
//!
//! - `asn1rt_nif:decode_ber_tlv/1` decodes one BER TLV from a binary or
//!   iolist, returning `{TLV, Rest}`.
//! - `asn1rt_nif:encode_ber_tlv/1` encodes a TLV tree back to a binary.
//! - `asn1rt_nif:encode_per_complete/1` packs an OTP-internal PER instruction
//!   stream into its final byte-aligned binary.
//!
//! ## Quick start
//!
//! BEAM code calls the OTP NIF entry points directly. For example,
//! `asn1rt_nif:decode_ber_tlv(<<2, 1, 5>>)` returns
//! `{{2, <<5>>}, <<>>}`.
//!
//! Each `#[bif]` contributes its lexical `NativeCall` and `BifArgs` body
//! to the canonical inventory. The bodies project the caller's resident argument in
//! place, retain only owned bytes or scalar codec state, and build every
//! synchronous result at the destination. Malformed BER retains only its
//! Term-free failure value in a one-shot destination recipe.
//!
//! ## Background: what these BIFs back
//!
//! ASN.1 BER (Basic Encoding Rules) and DER (Distinguished Encoding Rules)
//! are the wire formats for X.509 certificates. OTP's `:public_key`
//! application parses and emits certificates through the `asn1rt_nif` NIF, and
//! `:ssl` certificate validation depends on the same path. OTP ships these as
//! native code for speed; DREAM implements them directly in Rust as BIFs
//! registered under the `asn1rt_nif` module, so generated Erlang and
//! `:public_key` code calls them unmodified.
//!
//! The codec reproduces OTP's exact term shape: tags are packed into a single
//! unsigned integer (class bits in the upper bits, tag number in the lower
//! bits), and a value is either a binary (primitive element) or a list of
//! nested `{Tag, Value}` tuples (constructed element). No external ASN.1
//! library is pulled in; the codec is written directly against the OTP
//! behaviour.
//!
//! Encoding validates and sizes the tree into a flat, heap-backed plan before
//! emitting into one pre-sized output buffer. Constructed subtrees are not
//! copied through each ancestor, and deeply nested valid input does not consume
//! the Rust call stack.
//!
//! ## Main entry points
//!
//! - `dreamvm_bif_traits::BifRegistration`: the inventory surface.
//! - The three `#[bif]` declarations: the shared OTP-visible MFA authority.
//!
//! ## Related crates
//!
//! - `dreamvm-term`: resident term projection and destination building.
//! - `dreamvm-error`: destination recipes for BER decode failures.
//! - `dreamvm-bif-erlang`: the sibling BIF family covering `erlang:*` and
//!   related modules.
//!
//! OTP's loaded `ssl.beam` reaches these codecs through `public_key.beam`.
//!
//! ## Runtime stance
//!
//! Sans-io: pure data conversion with no I/O or executor dependency. Selected
//! malformed BER retains one scalar failure recipe for destination-owned
//! exception construction. Safe Rust throughout (`#![forbid(unsafe_code)]`).
//!
//! Out of scope: schema-driven ASN.1 compilation (OTP's ASN.1 compiler
//! generates Erlang modules that call these BIFs; compiling arbitrary
//! schemas is not this crate's job), PEM parsing (handled by pure-Erlang OTP
//! stdlib), and public-key cryptography (which lives in `dreamvm-bif-crypto`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ber;
mod ber_document;
#[doc(hidden)]
pub mod core_bifs;
mod iolist;
mod per;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;

use crate::iolist::SelectedIolistFailure;
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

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

/// Returns the `{error, Code}` tuple as the BIF result.
fn selected_error_code<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    code: i64,
) -> NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom("error".parse().expect("static error atom"))?;
        let code = builder.small(code)?;
        let result = builder.tuple(&[error, code])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_terminal_failure(call, failure))
}

/// Retain both selected ASN.1 lexical provider modules in the final binary.
///
/// The inventory rows share object files with these callbacks. The facade
/// calls this link-only anchor before collecting distributed inventory so BER
/// and PER cannot disappear under linker dead stripping.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        ber::decode_ber_tlv_selected_shim as *const (),
        ber::encode_ber_tlv_selected_shim as *const (),
        per::encode_per_complete_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

#[cfg(test)]
mod selected_tests {
    use core::task::{Context, Poll, Waker};

    use dreamvm_bif_traits::{
        BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend,
        NativeCallBrand, NativeOutcome, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope,
        TermScopeBackend,
    };
    use dreamvm_error::{
        Class, OwnedException, ResumeContext, ResumeContextTerminal, ResumeDestination,
        ResumeFailure,
    };
    use dreamvm_term::{
        ExecutionWord, OwnedBinaryBytes, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase,
        RegionSetListItem, RegionSetListVisit, RegionSetOwner, RegionSetPinnedTerm,
        SchedulerTermLease, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    struct ResidentArg {
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        word: ExecutionWord,
    }

    impl TermScopeBackend for ResidentArg {
        fn argument_count(&self) -> usize {
            1
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            if index != 0 {
                return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            if left != 0 || right != 0 {
                return Err(BifArgAccessRejection::OutOfRange {
                    index: left.max(right),
                    len: 1,
                });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |left| {
                    self.owner
                        .with_term_ref(&self.lease, self.word, |right| visitor.visit(left, right))
                        .expect("the same admitted root remains valid")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index == 0 {
                Ok(1)
            } else {
                Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
            }
        }
    }

    #[derive(Default)]
    struct RecordingCall {
        builds: Vec<PreparedTermBuildPlan>,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for RecordingCall {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            plan: PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
            self.builds.push(plan);
            Ok(())
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    #[derive(Default)]
    struct RecordingResume {
        raised: Option<Class>,
        plan: Option<PreparedTermBuildPlan>,
    }

    impl ResumeDestination for RecordingResume {
        fn install_return_term(
            &mut self,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            unreachable!("decode failure recipes do not return")
        }

        fn install_raise_term(
            &mut self,
            class: Class,
            plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.raised = Some(class);
            self.plan = Some(plan);
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: OwnedException,
        ) -> Result<(), ResumeFailure> {
            unreachable!("decode failure recipes build the exact exception term")
        }
    }

    fn resident_arg(plan: PreparedTermBuildPlan) -> ResidentArg {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let plan = plan
            .prepare_same_vm_process_term_build(
                |atom: erly_symbols::Atom| -> Result<
                    dreamvm_term::AtomIndex,
                    core::convert::Infallible,
                > {
                    Ok(dreamvm_term::atom_registry::intern_atom(&atom))
                },
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let word = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        ResidentArg { owner, lease, word }
    }

    fn binary_arg(bytes: Vec<u8>) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let value = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                builder.select_result(value)
            })
            .unwrap(),
        )
    }

    fn small_arg(value: i64) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let value = builder.small(value)?;
                builder.select_result(value)
            })
            .unwrap(),
        )
    }

    fn primitive_tlv_arg(tag: i64, bytes: Vec<u8>) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let tag = builder.small(tag)?;
                let value = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                let tlv = builder.tuple(&[tag, value])?;
                builder.select_result(tlv)
            })
            .unwrap(),
        )
    }

    fn constructed_tlv_arg(improper: bool) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let integer_tag = builder.small(2)?;
                let integer_value = builder.binary(OwnedBinaryBytes::from_vec(vec![1]))?;
                let integer = builder.tuple(&[integer_tag, integer_value])?;
                let octets_tag = builder.small(4)?;
                let octets_value = builder.binary(OwnedBinaryBytes::from_vec(vec![2]))?;
                let octets = builder.tuple(&[octets_tag, octets_value])?;
                let tail = if improper {
                    octets
                } else {
                    let nil = builder.nil()?;
                    builder.cons(octets, nil)?
                };
                let children = builder.cons(integer, tail)?;
                let sequence_tag = builder.small(16)?;
                let sequence = builder.tuple(&[sequence_tag, children])?;
                builder.select_result(sequence)
            })
            .unwrap(),
        )
    }

    fn deep_iolist_arg(depth: usize) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let mut value = builder.binary(OwnedBinaryBytes::from_vec(vec![1]))?;
                for _ in 0..depth {
                    let nil = builder.nil()?;
                    value = builder.cons(value, nil)?;
                }
                builder.select_result(value)
            })
            .unwrap(),
        )
    }

    fn deep_constructed_tlv_arg(depth: usize) -> ResidentArg {
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let leaf_tag = builder.small(2)?;
                let leaf_value = builder.binary(OwnedBinaryBytes::from_vec(vec![0]))?;
                let mut value = builder.tuple(&[leaf_tag, leaf_value])?;
                for _ in 0..depth {
                    let nil = builder.nil()?;
                    let children = builder.cons(value, nil)?;
                    let sequence_tag = builder.small(16)?;
                    value = builder.tuple(&[sequence_tag, children])?;
                }
                builder.select_result(value)
            })
            .unwrap(),
        )
    }

    fn assert_deep_definite_ber(encoded: &[u8], depth: usize) {
        let mut cursor = 0usize;
        for _ in 0..depth {
            assert_eq!(encoded.get(cursor), Some(&0x30));
            cursor += 1;
            let first = *encoded.get(cursor).expect("constructed length");
            cursor += 1;
            let content_len = if first & 0x80 == 0 {
                usize::from(first)
            } else {
                let octets = usize::from(first & 0x7f);
                assert!((1..=core::mem::size_of::<usize>()).contains(&octets));
                let mut length = 0usize;
                for _ in 0..octets {
                    length = length
                        .checked_mul(256)
                        .and_then(|value| value.checked_add(usize::from(encoded[cursor])))
                        .expect("encoded BER length fits storage");
                    cursor += 1;
                }
                length
            };
            assert_eq!(
                cursor.checked_add(content_len),
                Some(encoded.len()),
                "every one-child wrapper contains the complete remaining TLV"
            );
        }
        assert_eq!(&encoded[cursor..], &[0x02, 0x01, 0x00]);
    }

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

    fn installed_binary(plan: PreparedTermBuildPlan) -> Vec<u8> {
        let installed = resident_arg(plan);
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |value| {
                value.as_binary_bytes().unwrap().unwrap()
            })
            .unwrap()
    }

    fn assert_error_code(plan: PreparedTermBuildPlan, expected: i64) {
        let installed = resident_arg(plan);
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |value| {
                assert_eq!(value.tuple_arity().unwrap(), Some(2));
                value
                    .with_tuple_element(0, |atom| {
                        assert_eq!(
                            atom.as_atom().unwrap(),
                            Some("error".parse().expect("static error atom"))
                        );
                    })
                    .unwrap()
                    .unwrap();
                value
                    .with_tuple_element(1, |code| assert_eq!(code.as_small(), Some(expected)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }

    fn document_tlv_arg(bytes: Vec<u8>) -> ResidentArg {
        let document = super::ber_document::BerDocument::decode(bytes)
            .expect("oracle BER document must decode");
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let mut rendered = vec![None; document.nodes().len()];
                for (id, node) in document.nodes().rev() {
                    let value = match node.form() {
                        super::ber_document::BerForm::Primitive => {
                            builder.binary(OwnedBinaryBytes::from_vec(
                                document
                                    .content(id)
                                    .expect("document content range")
                                    .to_vec(),
                            ))?
                        }
                        super::ber_document::BerForm::Constructed => {
                            let mut list = builder.nil()?;
                            for child in node.children().iter().rev() {
                                let child = rendered[child.index()]
                                    .take()
                                    .expect("child rendered before parent");
                                list = builder.cons(child, list)?;
                            }
                            list
                        }
                    };
                    let tag = builder.small(i64::from(node.otp_tag_uint()))?;
                    rendered[id.index()] = Some(builder.tuple(&[tag, value])?);
                }
                builder.select_result(
                    rendered[document.root().index()]
                        .take()
                        .expect("root rendered"),
                )
            })
            .unwrap(),
        )
    }

    fn oracle_encode_arg(tag: i64, kind: &str, bytes: Vec<u8>) -> ResidentArg {
        let kind = kind.to_owned();
        resident_arg(
            PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let tag = builder.small(tag)?;
                let value = match kind.as_str() {
                    "primitive" => builder.binary(OwnedBinaryBytes::from_vec(bytes))?,
                    "empty_constructed" => builder.nil()?,
                    "bad_value_int" => builder.small(7)?,
                    other => panic!("unknown selected oracle encode value: {other}"),
                };
                let tlv = builder.tuple(&[tag, value])?;
                builder.select_result(tlv)
            })
            .unwrap(),
        )
    }

    fn hex_to_bytes(value: &str) -> Vec<u8> {
        let value: String = value.chars().filter(|byte| !byte.is_whitespace()).collect();
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).expect("oracle hex byte"))
            .collect()
    }

    #[derive(Debug, serde::Deserialize)]
    struct SelectedOracleProvenance {
        otp_version: String,
    }

    #[derive(Debug, serde::Deserialize)]
    struct SelectedOracleEntry {
        name: String,
        bif: String,
        input_hex: String,
        expected_tag: Option<i64>,
        expected_value_hex: Option<String>,
        expected_value_kind: Option<String>,
        expected_child_count: Option<usize>,
        expected_rest_hex: Option<String>,
        expected_roundtrip_hex: Option<String>,
        expected_output_hex: Option<String>,
        expected_error_code: Option<i64>,
        expected_decode_error_reason: Option<String>,
        expected_decode_error_pos: Option<i64>,
        encode_tag: Option<i64>,
        encode_value_kind: Option<String>,
        encode_value_hex: Option<String>,
        expected_encode_error_code: Option<i64>,
    }

    #[derive(Debug, serde::Deserialize)]
    struct SelectedOracleFile {
        provenance: SelectedOracleProvenance,
        entries: Vec<SelectedOracleEntry>,
    }

    fn assert_decode_plan(plan: PreparedTermBuildPlan, entry: &SelectedOracleEntry) {
        let installed = resident_arg(plan);
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |result| {
                assert_eq!(result.tuple_arity().unwrap(), Some(2), "{}", entry.name);
                result
                    .with_tuple_element(0, |tlv| {
                        assert_eq!(tlv.tuple_arity().unwrap(), Some(2), "{}", entry.name);
                        tlv.with_tuple_element(0, |tag| {
                            assert_eq!(tag.as_small(), entry.expected_tag, "{}", entry.name);
                        })
                        .unwrap()
                        .unwrap();
                        tlv.with_tuple_element(1, |value| {
                            match entry
                                .expected_value_kind
                                .as_deref()
                                .expect("decode oracle value kind")
                            {
                                "primitive" => assert_eq!(
                                    value.as_binary_bytes().unwrap().unwrap(),
                                    hex_to_bytes(
                                        entry
                                            .expected_value_hex
                                            .as_deref()
                                            .expect("primitive oracle bytes")
                                    ),
                                    "{}",
                                    entry.name
                                ),
                                "constructed" => {
                                    let visit = value.visit_list(usize::MAX, |_| true).unwrap();
                                    assert_eq!(
                                        visit,
                                        RegionSetListVisit::Proper {
                                            elements: entry
                                                .expected_child_count
                                                .expect("constructed child count")
                                        },
                                        "{}",
                                        entry.name
                                    );
                                }
                                other => panic!("unknown decode oracle kind: {other}"),
                            }
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                result
                    .with_tuple_element(1, |rest| {
                        assert_eq!(
                            rest.as_binary_bytes().unwrap().unwrap(),
                            hex_to_bytes(
                                entry
                                    .expected_rest_hex
                                    .as_deref()
                                    .expect("decode oracle rest")
                            ),
                            "{}",
                            entry.name
                        );
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }

    fn resume_exit_plan(outcome: ObservedOutcome) -> PreparedTermBuildPlan {
        let ObservedOutcome::TrapFuture(mut future) = outcome else {
            panic!("decode error must defer its exact exit recipe")
        };
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(dreamvm_error::TrapCompletion::Resume(recipe)) =
            future.as_mut().poll(&mut context)
        else {
            panic!("scalar BER failure recipe must be ready")
        };
        let mut destination = RecordingResume::default();
        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe.resume(&mut context).unwrap();
        assert!(disposition.raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.raised, Some(Class::Exit));
        destination.plan.expect("exact BER exit plan")
    }

    fn assert_exit_plan(plan: PreparedTermBuildPlan, reason: &str, position: i64) {
        let installed = resident_arg(plan);
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |outer| {
                assert_eq!(outer.tuple_arity().unwrap(), Some(2));
                outer
                    .with_tuple_element(0, |error| {
                        assert_eq!(
                            error.as_atom().unwrap(),
                            Some("error".parse().expect("static error atom"))
                        );
                    })
                    .unwrap()
                    .unwrap();
                outer
                    .with_tuple_element(1, |asn1_tuple| {
                        assert_eq!(asn1_tuple.tuple_arity().unwrap(), Some(2));
                        asn1_tuple
                            .with_tuple_element(0, |asn1| {
                                assert_eq!(
                                    asn1.as_atom().unwrap(),
                                    Some("asn1".parse().expect("static ASN.1 atom"))
                                );
                            })
                            .unwrap()
                            .unwrap();
                        asn1_tuple
                            .with_tuple_element(1, |reason_position| {
                                assert_eq!(reason_position.tuple_arity().unwrap(), Some(2));
                                reason_position
                                    .with_tuple_element(0, |actual| {
                                        assert_eq!(
                                            actual.as_atom().unwrap(),
                                            Some(reason.parse().expect("oracle reason atom"))
                                        );
                                    })
                                    .unwrap()
                                    .unwrap();
                                reason_position
                                    .with_tuple_element(1, |actual| {
                                        assert_eq!(actual.as_small(), Some(position));
                                    })
                                    .unwrap()
                                    .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }

    enum ObservedOutcome {
        Return,
        Except,
        TrapFuture(dreamvm_error::TrapFuture),
    }

    fn run(
        argument: &ResidentArg,
        bif: dreamvm_bif_traits::BifFn,
    ) -> (ObservedOutcome, RecordingCall) {
        let brand = NativeCallBrand::new();
        let mut backend = RecordingCall::default();
        let scope = TermScope::from_backend(&brand, argument);
        let args = BifArgs::from_scope(scope);
        let outcome = {
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            bif(&mut call, args)
        };
        let observed = match outcome {
            NativeOutcome::Return(_) => ObservedOutcome::Return,
            NativeOutcome::Except(_) => ObservedOutcome::Except,
            NativeOutcome::TrapFuture(future) => ObservedOutcome::TrapFuture(future),
            NativeOutcome::YieldingBifStart(_) => {
                panic!("ASN.1 stateless providers do not yield")
            }
            NativeOutcome::NotHandled
            | NativeOutcome::MailboxAwaitStart(_)
            | NativeOutcome::ExitBuild(_) => {
                panic!("ASN.1 providers return only values or BER failures")
            }
        };
        (observed, backend)
    }

    #[test]
    fn selected_ber_and_per_install_typed_synchronous_terminals() {
        let (outcome, mut backend) = run(
            &primitive_tlv_arg(4, vec![1, 2, 3]),
            super::ber::encode_ber_tlv_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(backend.builds.len(), 1);
        assert_eq!(backend.exception, None);
        assert_eq!(
            installed_binary(backend.builds.pop().unwrap()),
            vec![4, 3, 1, 2, 3]
        );

        let (outcome, mut backend) = run(
            &constructed_tlv_arg(false),
            super::ber::encode_ber_tlv_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(
            installed_binary(backend.builds.pop().unwrap()),
            vec![0x30, 6, 2, 1, 1, 4, 1, 2]
        );

        let (outcome, mut backend) = run(
            &constructed_tlv_arg(true),
            super::ber::encode_ber_tlv_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(
            backend.builds.len(),
            1,
            "an improper child spine is a normal BER error tuple"
        );
        assert_error_code(backend.builds.pop().unwrap(), -1);

        let (outcome, mut backend) = run(&small_arg(7), super::ber::encode_ber_tlv_selected_shim);
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(
            backend.builds.len(),
            1,
            "malformed BER is a normal error tuple"
        );
        assert_error_code(backend.builds.pop().unwrap(), -1);

        let (outcome, mut backend) = run(
            &binary_arg(vec![1]),
            super::per::encode_per_complete_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(backend.builds.len(), 1);
        assert_eq!(installed_binary(backend.builds.pop().unwrap()), vec![0x80]);

        let (outcome, mut backend) = run(
            &binary_arg(vec![0xff]),
            super::per::encode_per_complete_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(
            backend.builds.len(),
            1,
            "malformed PER is a normal error tuple"
        );
        assert_error_code(backend.builds.pop().unwrap(), 49);

        let (outcome, backend) = run(&small_arg(7), super::per::encode_per_complete_selected_shim);
        assert!(matches!(outcome, ObservedOutcome::Except));
        assert_eq!(backend.exception, Some(ExceptionSpec::Badarg));
    }

    #[test]
    fn selected_decode_installs_the_complete_otp_term_graph() {
        let (outcome, mut backend) = run(
            &binary_arg(vec![
                0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02, 0xde, 0xad,
            ]),
            super::ber::decode_ber_tlv_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(backend.builds.len(), 1);
        let installed = resident_arg(backend.builds.pop().unwrap());
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |result| {
                assert_eq!(result.tuple_arity().unwrap(), Some(2));
                result
                    .with_tuple_element(0, |tlv| {
                        assert_eq!(tlv.tuple_arity().unwrap(), Some(2));
                        tlv.with_tuple_element(0, |tag| {
                            assert_eq!(tag.as_small(), Some(16));
                        })
                        .unwrap()
                        .unwrap();
                        tlv.with_tuple_element(1, |children| {
                            let mut ordinal = 0usize;
                            let visit = children
                                .visit_list(usize::MAX, |item| {
                                    let RegionSetListItem::Element(child) = item else {
                                        panic!("decoded constructed value must be proper")
                                    };
                                    assert_eq!(child.tuple_arity().unwrap(), Some(2));
                                    child
                                        .with_tuple_element(0, |tag| {
                                            assert_eq!(tag.as_small(), Some(2));
                                        })
                                        .unwrap()
                                        .unwrap();
                                    child
                                        .with_tuple_element(1, |bytes| {
                                            assert_eq!(
                                                bytes.as_binary_bytes().unwrap().unwrap(),
                                                vec![u8::try_from(ordinal + 1).unwrap()]
                                            );
                                        })
                                        .unwrap()
                                        .unwrap();
                                    ordinal += 1;
                                    true
                                })
                                .unwrap();
                            assert_eq!(visit, RegionSetListVisit::Proper { elements: 2 });
                            assert_eq!(ordinal, 2);
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                result
                    .with_tuple_element(1, |rest| {
                        assert_eq!(rest.as_binary_bytes().unwrap().unwrap(), vec![0xde, 0xad]);
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }

    #[test]
    fn selected_iolist_and_ber_encode_cross_the_retired_depth_guard() {
        const DEPTH: usize = 2_048;

        let (outcome, mut backend) = run(
            &deep_iolist_arg(DEPTH),
            super::per::encode_per_complete_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        assert_eq!(
            installed_binary(backend.builds.pop().expect("deep PER return")),
            vec![0x80]
        );

        let (outcome, mut backend) = run(
            &deep_constructed_tlv_arg(DEPTH),
            super::ber::encode_ber_tlv_selected_shim,
        );
        assert!(matches!(outcome, ObservedOutcome::Return));
        let encoded = installed_binary(backend.builds.pop().expect("deep BER return"));
        // Pinned OTP 29.0.5 accepts this depth and emits 8,026 bytes. Each
        // wrapper below is then checked against its exact remaining extent.
        assert_eq!(encoded.len(), 8_026);
        assert_deep_definite_ber(&encoded, DEPTH);
    }

    #[test]
    fn selected_decode_preserves_the_pinned_otp_depth_failure() {
        const DEPTH: usize = 1_025;
        let (outcome, backend) = run(
            &binary_arg(nested_indefinite_ber(DEPTH)),
            super::ber::decode_ber_tlv_selected_shim,
        );
        assert!(backend.builds.is_empty());
        assert_exit_plan(resume_exit_plan(outcome), "unknown", 1_025);
    }

    #[test]
    fn selected_provider_replays_the_pinned_otp_oracle() {
        let oracle: SelectedOracleFile =
            toml::from_str(include_str!("../tests/oracles/asn1_ber_oracle.toml"))
                .expect("selected ASN.1 oracle");
        assert_eq!(oracle.provenance.otp_version, "29.0.5");
        assert!(!oracle.entries.is_empty(), "asn1 oracle has no entries");

        let mut dispatched = 0usize;
        for entry in &oracle.entries {
            let input = hex_to_bytes(&entry.input_hex);
            match entry.bif.as_str() {
                "encode_per_complete" => {
                    let (outcome, mut backend) = run(
                        &binary_arg(input),
                        super::per::encode_per_complete_selected_shim,
                    );
                    assert!(matches!(outcome, ObservedOutcome::Return), "{}", entry.name);
                    let plan = backend.builds.pop().expect("selected PER result");
                    if let Some(expected) = entry.expected_output_hex.as_deref() {
                        assert_eq!(
                            installed_binary(plan),
                            hex_to_bytes(expected),
                            "{}",
                            entry.name
                        );
                    } else {
                        assert_error_code(plan, entry.expected_error_code.expect("PER error code"));
                    }
                }
                "decode_ber_tlv" => {
                    let (outcome, mut backend) =
                        run(&binary_arg(input), super::ber::decode_ber_tlv_selected_shim);
                    assert!(matches!(outcome, ObservedOutcome::Return), "{}", entry.name);
                    assert_decode_plan(
                        backend.builds.pop().expect("selected BER decode result"),
                        entry,
                    );
                }
                "roundtrip" => {
                    let (outcome, mut backend) = run(
                        &document_tlv_arg(input),
                        super::ber::encode_ber_tlv_selected_shim,
                    );
                    assert!(matches!(outcome, ObservedOutcome::Return), "{}", entry.name);
                    assert_eq!(
                        installed_binary(backend.builds.pop().expect("roundtrip result")),
                        hex_to_bytes(
                            entry
                                .expected_roundtrip_hex
                                .as_deref()
                                .expect("roundtrip oracle bytes")
                        ),
                        "{}",
                        entry.name
                    );
                }
                "decode_error" => {
                    let (outcome, backend) =
                        run(&binary_arg(input), super::ber::decode_ber_tlv_selected_shim);
                    assert!(backend.builds.is_empty(), "{}", entry.name);
                    assert_exit_plan(
                        resume_exit_plan(outcome),
                        entry
                            .expected_decode_error_reason
                            .as_deref()
                            .expect("decode error reason"),
                        entry
                            .expected_decode_error_pos
                            .expect("decode error position"),
                    );
                }
                "encode" => {
                    let argument = oracle_encode_arg(
                        entry.encode_tag.expect("encode tag"),
                        entry
                            .encode_value_kind
                            .as_deref()
                            .expect("encode value kind"),
                        hex_to_bytes(entry.encode_value_hex.as_deref().unwrap_or_default()),
                    );
                    let (outcome, mut backend) =
                        run(&argument, super::ber::encode_ber_tlv_selected_shim);
                    assert!(matches!(outcome, ObservedOutcome::Return), "{}", entry.name);
                    let plan = backend.builds.pop().expect("selected BER encode result");
                    if let Some(expected) = entry.expected_output_hex.as_deref() {
                        assert_eq!(
                            installed_binary(plan),
                            hex_to_bytes(expected),
                            "{}",
                            entry.name
                        );
                    } else {
                        assert_error_code(
                            plan,
                            entry
                                .expected_encode_error_code
                                .expect("BER encode error code"),
                        );
                    }
                }
                other => panic!("unknown selected ASN.1 oracle BIF: {other}"),
            }
            dispatched += 1;
        }

        assert_eq!(
            dispatched,
            oracle.entries.len(),
            "every asn1 oracle entry must be dispatched"
        );
    }

    #[test]
    fn selected_malformed_ber_retains_exact_exit_recipe() {
        let (outcome, backend) = run(
            &binary_arg(vec![0x04, 0x02, 0x01]),
            super::ber::decode_ber_tlv_selected_shim,
        );
        assert!(backend.builds.is_empty());
        let ObservedOutcome::TrapFuture(mut future) = outcome else {
            panic!("malformed BER must defer its exact exit term recipe")
        };
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(dreamvm_error::TrapCompletion::Resume(recipe)) =
            future.as_mut().poll(&mut context)
        else {
            panic!("scalar BER failure recipe must be ready")
        };
        let mut destination = RecordingResume::default();
        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe.resume(&mut context).unwrap();
        assert!(disposition.raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.raised, Some(Class::Exit));
        let installed = resident_arg(destination.plan.take().expect("exact exit plan"));
        installed
            .owner
            .with_term_ref(&installed.lease, installed.word, |outer| {
                assert_eq!(outer.tuple_arity().unwrap(), Some(2));
                outer
                    .with_tuple_element(0, |error| {
                        assert_eq!(
                            error.as_atom().unwrap(),
                            Some("error".parse().expect("static error atom"))
                        );
                    })
                    .unwrap()
                    .unwrap();
                outer
                    .with_tuple_element(1, |asn1_tuple| {
                        assert_eq!(asn1_tuple.tuple_arity().unwrap(), Some(2));
                        asn1_tuple
                            .with_tuple_element(0, |asn1| {
                                assert_eq!(
                                    asn1.as_atom().unwrap(),
                                    Some("asn1".parse().expect("static ASN.1 atom"))
                                );
                            })
                            .unwrap()
                            .unwrap();
                        asn1_tuple
                            .with_tuple_element(1, |reason_position| {
                                assert_eq!(reason_position.tuple_arity().unwrap(), Some(2));
                                reason_position
                                    .with_tuple_element(0, |reason| {
                                        assert_eq!(
                                            reason.as_atom().unwrap(),
                                            Some(
                                                "invalid_value"
                                                    .parse()
                                                    .expect("static reason atom")
                                            )
                                        );
                                    })
                                    .unwrap()
                                    .unwrap();
                                reason_position
                                    .with_tuple_element(1, |position| {
                                        assert_eq!(position.as_small(), Some(1));
                                    })
                                    .unwrap()
                                    .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }
}
