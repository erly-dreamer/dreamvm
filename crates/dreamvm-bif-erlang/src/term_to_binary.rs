//! Erlang's external-term-format BIFs.
//!
//! `dreamvm-etf` owns encoding, decoding, safe atom checks, and resource
//! limits. This module parses BEAM option lists, applies compression, updates
//! the node atom table, validates safe external funs against loaded code, and
//! maps failures to Erlang exceptions.
//!
//! `term_to_binary/2` supports OTP's compression and minor-version options.
//! `external_size/1,2` measures the uncompressed form through the same semantic
//! writer, without retaining encoded bytes or publishing MagicRef recovery.
//! `binary_to_term/2` supports `safe` and `used`, plus DREAM's
//! `{max_term_depth, N}` and `{max_term_size, N}` limits. OTP's external-term
//! implementation is the behavioral authority.

use crate::extensions::dream_extensions_enabled;
use dreamvm_alloc::{AllocationCategory, with_current_category};
use dreamvm_bif_traits::ExportLookup;

use dreamvm_bif_traits::{
    BifArgs, NativeCall, NifCallTermDocument, NifLoadBigIntSign, NifLoadFunHeader, NifLoadFunKind,
    NifLoadTermDocument, NifLoadTermDocumentParts, NifLoadTermNode, NifLoadTermNodeId,
    NifLoadTermNodeKind, NifLoadTermRange,
};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingEtfDecodeOptions, YieldingEtfEncodeOptions, YieldingEtfMinorVersion, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

use dreamvm_term::VmIdentityDomain;

use num_traits::ToPrimitive;

use std::collections::VecDeque;

use std::sync::Arc;

// ---------------------------------------------------------------------------
// Rust-callable encode-options surface (v0.8 B6 term services)
// ---------------------------------------------------------------------------
//
// The codec's external encoding gains a named options struct so real consumers
// -- content addressing, signatures -- can ask for the guarantees by name
// instead of relying on the (in OTP: unspecified) plain map order. This is a
// thin public adapter over the shipped `term_to_binary/2` machinery
// ([`T2bOptions`] + [`encode_term`]); it re-uses the same encoder, so its bytes
// are byte-identical to the BIF for the same options. Canonical-by-default
// stays: DREAM's map encoding is already term-sorted, so `deterministic` changes
// no output (it is validated and honoured as a documented guarantee, not a
// transform).

// ---------------------------------------------------------------------------
// BIFs
// ---------------------------------------------------------------------------

const SELECTED_ETF_WORK_PER_SLICE: u32 = 256;

#[derive(Clone, Copy)]
enum SelectedEtfPurpose {
    Encode,
    ExternalSize,
    Decode,
}

struct SelectedEtfSeed {
    purpose: SelectedEtfPurpose,
    has_options: bool,
    iovec: bool,
}

impl YieldingBifSeed for SelectedEtfSeed {
    fn root_seed_count(&self) -> usize {
        usize::from(self.has_options) + 1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (source, options) = match (self.has_options, roots) {
            (false, [source]) => (*source, None),
            (true, [source, options]) => (*source, Some(*options)),
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(SelectedEtfContinuation {
            purpose: self.purpose,
            iovec: self.iovec,
            source,
            options,
            option: None,
            option_key: None,
            option_value: None,
            encode: YieldingEtfEncodeOptions::default(),
            decode: YieldingEtfDecodeOptions::default(),
            iovec_sources: Vec::new(),
            iovec_segments: Vec::new(),
            runtime: SelectedEtfRuntime::New,
            semantic_remainder: 0,
            byte_remainder: 0,
            base_reduction_pending: true,
        }))
    }
}

struct SelectedEtfContinuation {
    purpose: SelectedEtfPurpose,
    iovec: bool,
    source: YieldingRootId,
    options: Option<YieldingRootId>,
    option: Option<YieldingRootId>,
    option_key: Option<YieldingRootId>,
    option_value: Option<YieldingRootId>,
    encode: YieldingEtfEncodeOptions,
    decode: YieldingEtfDecodeOptions,
    iovec_sources: Vec<SelectedEtfIovecSource>,
    iovec_segments: Vec<dreamvm_etf::SelectedEtfIovecSegment>,
    runtime: SelectedEtfRuntime,
    semantic_remainder: usize,
    byte_remainder: usize,
    base_reduction_pending: bool,
}

struct SelectedEtfIovecSource {
    source: dreamvm_term::PreparedResidentBinaryMatchSource,
    root: YieldingRootId,
    whole_binary: bool,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the move-only encoder continuation stays inline so state transitions do not add allocations"
)]
enum SelectedEtfRuntime {
    New,
    Encoding {
        stream: dreamvm_etf::SelectedEtfEncodeStream,
        frames: Vec<SelectedEtfEncodeFrame>,
    },
    EncodeFinish(dreamvm_etf::SelectedEtfEncodeFinishSession),
    ExternalSizeReady {
        size: usize,
    },
    EncodeBufferReady {
        bytes: Vec<u8>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
    },
    EncodeBufferFlatten {
        bytes: Vec<u8>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        offset: usize,
    },
    EncodeReady {
        chunks: VecDeque<dreamvm_etf::EncodedEtfChunk>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        next: usize,
        total: usize,
    },
    EncodeFlatten {
        chunks: VecDeque<dreamvm_etf::EncodedEtfChunk>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        bytes: Vec<u8>,
        chunk_offset: usize,
    },
    EncodeTerminal {
        bytes: Vec<u8>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
    },
    EncodeIovecCopiedBuffer {
        bytes: Vec<u8>,
        parts: YieldingRootId,
        copied: Vec<u8>,
        next_segment: usize,
        segment_offset: usize,
    },
    EncodeIovecBuild {
        parts: YieldingRootId,
        next_segment: usize,
        copied_source: dreamvm_term::PreparedResidentBinaryMatchSource,
        remaining_copied: usize,
    },
    EncodeTerminalCopy {
        bytes: Vec<u8>,
        copy: Vec<u8>,
        copied: usize,
    },
    EncodeInstall {
        bytes: Vec<u8>,
        copy: Vec<u8>,
    },
    EncodeMagicSave {
        bytes: Vec<u8>,
        reference: dreamvm_term::Ref,
        payload: dreamvm_term::MagicPayload,
        remaining: dreamvm_etf::SelectedEtfMagicSaveCursor,
    },
    DecodeCopy {
        bytes: Vec<u8>,
        copied: usize,
        target_len: usize,
    },
    Decoding(dreamvm_etf::SelectedEtfDecodeSession),
    DecodeReady {
        recipe: dreamvm_etf::SelectedEtfTermBuildRecipe,
        session: dreamvm_etf::SelectedEtfPlanSession,
    },
}

enum SelectedEtfEncodeFrame {
    Value {
        root: YieldingRootId,
        release: bool,
    },
    Tuple {
        root: YieldingRootId,
        arity: usize,
        next: usize,
        release: bool,
        begun: bool,
    },
    Binary {
        root: YieldingRootId,
        bit_len: u64,
        bit_offset: u64,
        release: bool,
        begun: bool,
        retained_for_iovec: bool,
    },
    BigInt {
        sign: dreamvm_term::FragmentBigIntSign,
        limbs: Vec<u64>,
        next: usize,
        begun: bool,
    },
    Fun {
        root: YieldingRootId,
        next: usize,
        release: bool,
        begun: bool,
    },
    MapDrain {
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        pair_count: usize,
        source: YieldingRootId,
        release: bool,
    },
    MapEmit {
        cursor: YieldingRootId,
        pair_count: usize,
        source: YieldingRootId,
        association: Option<YieldingRootId>,
        key: Option<YieldingRootId>,
        value: Option<YieldingRootId>,
        release: bool,
        begun: bool,
    },
    NativeRecord {
        root: YieldingRootId,
        field_names: Option<Box<[erly_symbols::Atom]>>,
        field_next: usize,
        value_next: usize,
        value_root: Option<YieldingRootId>,
        value_announced: bool,
        release: bool,
        begun: bool,
    },
    ListScan {
        cursor: YieldingRootId,
        values: Vec<YieldingRootId>,
        byte_list: bool,
    },
    ListEmit {
        values: Vec<YieldingRootId>,
        next: usize,
        tail: Option<YieldingRootId>,
        byte_list: bool,
        begun: bool,
    },
    End,
    EndRoot {
        root: YieldingRootId,
        release: bool,
    },
}

enum SelectedEtfEncodeAdvance {
    Advanced(usize),
    Retry,
    Complete,
    Badarg,
    Badopt,
    SystemLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedEtfOptionStep {
    Pending,
    Ready,
    Badarg,
}

impl SelectedEtfContinuation {
    fn push_encode_event(
        stream: &mut dreamvm_etf::SelectedEtfEncodeStream,
        event: dreamvm_etf::SelectedEtfEncodeEvent,
    ) -> SelectedEtfEncodeAdvance {
        match stream.push(event) {
            Ok(()) => SelectedEtfEncodeAdvance::Advanced(1),
            Err(dreamvm_etf::SelectedEtfEncodeFailure::Capacity) => SelectedEtfEncodeAdvance::Retry,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                | dreamvm_etf::SelectedEtfEncodeFailure::Compression,
            ) => SelectedEtfEncodeAdvance::SystemLimit,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_)
                | dreamvm_etf::SelectedEtfEncodeFailure::Etf(_),
            ) => SelectedEtfEncodeAdvance::Badarg,
        }
    }

    fn advance_encode_frame(
        context: &mut YieldingResumeContext<'_>,
        stream: &mut dreamvm_etf::SelectedEtfEncodeStream,
        frames: &mut Vec<SelectedEtfEncodeFrame>,
        iovec_sources: &mut Vec<SelectedEtfIovecSource>,
    ) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
        use dreamvm_etf::SelectedEtfEncodeEvent as Event;
        use dreamvm_term::{LexicalTermClass as Class, RegionSetNumber};

        let Some(frame) = frames.pop() else {
            return Ok(SelectedEtfEncodeAdvance::Complete);
        };
        match frame {
            SelectedEtfEncodeFrame::Value { root, release } => {
                let class = context.etf_term_class(root)?;
                let event = match class {
                    Class::Integer => match context.number(root)? {
                        Some(RegionSetNumber::Small(value)) => Some(Event::Small(value)),
                        Some(RegionSetNumber::BigInt(value)) => {
                            let (sign, limbs) = value.to_u64_digits();
                            let sign = if sign == num_bigint::Sign::Minus {
                                dreamvm_term::FragmentBigIntSign::Negative
                            } else {
                                dreamvm_term::FragmentBigIntSign::Positive
                            };
                            frames.push(SelectedEtfEncodeFrame::BigInt {
                                sign,
                                limbs,
                                next: 0,
                                begun: false,
                            });
                            if release {
                                context.release_root(root)?;
                            }
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        Some(RegionSetNumber::Float(_)) | None => {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                    },
                    Class::Float => match context.number(root)? {
                        Some(RegionSetNumber::Float(value)) => Some(Event::Float(value)),
                        _ => return Ok(SelectedEtfEncodeAdvance::Badarg),
                    },
                    Class::Atom => context.atom_identity(root)?.map(Event::Atom),
                    Class::Nil => Some(Event::Nil),
                    Class::Reference | Class::Port | Class::Pid => {
                        match context.etf_identity(root)? {
                            Some(dreamvm_error::YieldingEtfIdentity::Reference(reference)) => {
                                Some(Event::Reference(reference))
                            }
                            Some(dreamvm_error::YieldingEtfIdentity::MagicReference {
                                reference,
                                payload,
                            }) => Some(Event::MagicReference { reference, payload }),
                            Some(dreamvm_error::YieldingEtfIdentity::Port(port)) => {
                                Some(Event::Port(port))
                            }
                            Some(dreamvm_error::YieldingEtfIdentity::Pid(pid)) => {
                                Some(Event::Pid(pid))
                            }
                            None => return Ok(SelectedEtfEncodeAdvance::Badarg),
                        }
                    }
                    Class::Tuple { arity } => {
                        frames.push(SelectedEtfEncodeFrame::Tuple {
                            root,
                            arity,
                            next: 0,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::ListCell => {
                        let cursor = match context.retain_root(root) {
                            Ok(cursor) => cursor,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        frames.push(SelectedEtfEncodeFrame::ListScan {
                            cursor,
                            values: Vec::new(),
                            byte_list: true,
                        });
                        if release {
                            context.release_root(root)?;
                        }
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Binary { bit_len } => {
                        frames.push(SelectedEtfEncodeFrame::Binary {
                            root,
                            bit_len,
                            bit_offset: 0,
                            release,
                            begun: false,
                            retained_for_iovec: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Function => {
                        if context.etf_fun_header(root)?.is_none() {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                        frames.push(SelectedEtfEncodeFrame::Fun {
                            root,
                            next: 0,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Map { pairs } => {
                        let snapshot_root = match context.retain_root(root) {
                            Ok(snapshot_root) => snapshot_root,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        let accumulator = match context.retain_etf_nil_root() {
                            Ok(accumulator) => accumulator,
                            Err(YieldingResumeFailure::Allocation) => {
                                context.release_root(snapshot_root)?;
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        let snapshot = match context.open_map_snapshot(
                            snapshot_root,
                            dreamvm_error::YieldingMapSnapshotDirection::Reverse,
                            dreamvm_error::YieldingMapSnapshotRole::Association,
                            dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
                        ) {
                            Ok(Some(snapshot)) => snapshot,
                            Ok(None) => {
                                context.release_root(accumulator)?;
                                context.release_root(snapshot_root)?;
                                return Ok(SelectedEtfEncodeAdvance::Badarg);
                            }
                            Err(YieldingResumeFailure::Allocation) => {
                                context.release_root(accumulator)?;
                                context.release_root(snapshot_root)?;
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => {
                                context.release_root(accumulator)?;
                                return Err(error);
                            }
                        };
                        frames.push(SelectedEtfEncodeFrame::MapDrain {
                            snapshot,
                            accumulator,
                            pair_count: pairs,
                            source: root,
                            release,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::NativeRecord { .. } => {
                        frames.push(SelectedEtfEncodeFrame::NativeRecord {
                            root,
                            field_names: None,
                            field_next: 0,
                            value_next: 0,
                            value_root: None,
                            value_announced: false,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Resource => {
                        return Ok(SelectedEtfEncodeAdvance::Badarg);
                    }
                };
                let Some(event) = event else {
                    return Ok(SelectedEtfEncodeAdvance::Badarg);
                };
                let result = Self::push_encode_event(stream, event);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Value { root, release });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Tuple {
                root,
                arity,
                next,
                release,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(stream, Event::BeginTuple { arity });
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if next < arity {
                    let child = match context.retain_tuple_element(root, next) {
                        Ok(child) => child,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::Tuple {
                                root,
                                arity,
                                next,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    };
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next: next + 1,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Binary {
                root,
                bit_len,
                bit_offset,
                release,
                begun,
                retained_for_iovec,
            } => {
                if !begun {
                    let iovec_scatter = if stream.uses_iovec_layout() {
                        let Some(scatter) = context.etf_iovec_scattered_payload(root)? else {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        };
                        scatter
                    } else {
                        false
                    };
                    let source = if iovec_scatter {
                        if iovec_sources.try_reserve(1).is_err() {
                            frames.push(SelectedEtfEncodeFrame::Binary {
                                root,
                                bit_len,
                                bit_offset,
                                release,
                                begun,
                                retained_for_iovec,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        let Some(source) = context.etf_iovec_binary_source(root)? else {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        };
                        if !source.etf_iovec_scattered_payload() {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                        Some(source)
                    } else {
                        None
                    };
                    let result = Self::push_encode_event(
                        stream,
                        Event::BeginBinary {
                            bit_len,
                            iovec_scatter,
                        },
                    );
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                        retained_for_iovec: matches!(result, SelectedEtfEncodeAdvance::Advanced(_))
                            && iovec_scatter,
                    });
                    if matches!(result, SelectedEtfEncodeAdvance::Advanced(_))
                        && let Some(source) = source
                    {
                        iovec_sources.push(SelectedEtfIovecSource {
                            source,
                            root,
                            whole_binary: bit_len.is_multiple_of(8),
                        });
                    }
                    return Ok(result);
                }
                if bit_offset < bit_len {
                    let width = u8::try_from((bit_len - bit_offset).min(64))
                        .expect("bounded ETF chunk fits u8");
                    let Some(bits) = context.etf_bitstring_chunk(root, bit_offset, width)? else {
                        return Ok(SelectedEtfEncodeAdvance::Badarg);
                    };
                    // Integer extraction is right-aligned; ETF chunks carry
                    // their significant bits at the high end of the word.
                    let bits = bits << (64 - u32::from(width));
                    let result =
                        Self::push_encode_event(stream, Event::BinaryChunk { bits, width });
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            bit_offset
                        } else {
                            bit_offset + u64::from(width)
                        },
                        release,
                        begun,
                        retained_for_iovec,
                    });
                    return Ok(result);
                }
                let result = Self::push_encode_event(stream, Event::EndBinary);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset,
                        release,
                        begun,
                        retained_for_iovec,
                    });
                } else if release && !retained_for_iovec {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::BigInt {
                sign,
                limbs,
                next,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(
                        stream,
                        Event::BeginBigInt {
                            sign,
                            limb_count: limbs.len(),
                        },
                    );
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if let Some(limb) = limbs.get(next).copied() {
                    let result = Self::push_encode_event(stream, Event::BigIntLimb(limb));
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            next
                        } else {
                            next + 1
                        },
                        begun,
                    });
                    return Ok(result);
                }
                let result = Self::push_encode_event(stream, Event::EndBigInt);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next,
                        begun,
                    });
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Fun {
                root,
                next,
                release,
                begun,
            } => {
                if !begun {
                    let event = Event::BeginFun(
                        context
                            .etf_fun_header(root)?
                            .ok_or(YieldingResumeFailure::Projection)?,
                    );
                    let result = Self::push_encode_event(stream, event);
                    if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        frames.push(SelectedEtfEncodeFrame::Fun {
                            root,
                            next,
                            release,
                            begun,
                        });
                        return Ok(result);
                    }
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next,
                        release,
                        begun: true,
                    });
                    return Ok(result);
                }
                let env_len = context
                    .etf_fun_header(root)?
                    .ok_or(YieldingResumeFailure::Projection)?
                    .env_len;
                if next < env_len {
                    let child = match context.retain_etf_fun_environment(root, next) {
                        Ok(child) => child,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::Fun {
                                root,
                                next,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    };
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next: next + 1,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::MapDrain {
                snapshot,
                accumulator,
                pair_count,
                source,
                release,
            } => match context.advance_map_snapshot(snapshot, accumulator)? {
                dreamvm_error::YieldingMapSnapshotStep::Pending { reductions } => {
                    frames.push(SelectedEtfEncodeFrame::MapDrain {
                        snapshot,
                        accumulator,
                        pair_count,
                        source,
                        release,
                    });
                    Ok(SelectedEtfEncodeAdvance::Advanced(reductions.max(1)))
                }
                dreamvm_error::YieldingMapSnapshotStep::End => {
                    frames.push(SelectedEtfEncodeFrame::MapEmit {
                        cursor: accumulator,
                        pair_count,
                        source,
                        association: None,
                        key: None,
                        value: None,
                        release,
                        begun: false,
                    });
                    Ok(SelectedEtfEncodeAdvance::Advanced(1))
                }
                dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more } => {
                    if has_more {
                        frames.push(SelectedEtfEncodeFrame::MapDrain {
                            snapshot,
                            accumulator,
                            pair_count,
                            source,
                            release,
                        });
                    } else {
                        frames.push(SelectedEtfEncodeFrame::MapEmit {
                            cursor: accumulator,
                            pair_count,
                            source,
                            association: None,
                            key: None,
                            value: None,
                            release,
                            begun: false,
                        });
                    }
                    Ok(SelectedEtfEncodeAdvance::Advanced(1))
                }
            },
            SelectedEtfEncodeFrame::MapEmit {
                cursor,
                pair_count,
                source,
                association,
                key,
                value,
                release,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(stream, Event::BeginMap { pair_count });
                    frames.push(SelectedEtfEncodeFrame::MapEmit {
                        cursor,
                        pair_count,
                        source,
                        association,
                        key,
                        value,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                let association = if let Some(association) = association {
                    association
                } else {
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            frames.push(SelectedEtfEncodeFrame::EndRoot {
                                root: source,
                                release,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        YieldingListCell::Improper => {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                        YieldingListCell::Cons { head } => {
                            if context.tuple_arity(head)? != Some(2) {
                                context.release_root(head)?;
                                return Ok(SelectedEtfEncodeAdvance::Badarg);
                            }
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(head),
                                key,
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                    }
                };
                let key = if let Some(key) = key {
                    key
                } else {
                    match context.retain_tuple_element(association, 0) {
                        Ok(key) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: Some(key),
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: None,
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    }
                };
                let value = if let Some(value) = value {
                    value
                } else {
                    match context.retain_tuple_element(association, 1) {
                        Ok(value) => value,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: Some(key),
                                value: None,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    }
                };
                context.release_root(association)?;
                frames.push(SelectedEtfEncodeFrame::MapEmit {
                    cursor,
                    pair_count,
                    source,
                    association: None,
                    key: None,
                    value: None,
                    release,
                    begun,
                });
                frames.push(SelectedEtfEncodeFrame::Value {
                    root: value,
                    release: true,
                });
                frames.push(SelectedEtfEncodeFrame::Value {
                    root: key,
                    release: true,
                });
                Ok(SelectedEtfEncodeAdvance::Advanced(1))
            }
            SelectedEtfEncodeFrame::NativeRecord {
                root,
                field_names,
                field_next,
                value_next,
                value_root,
                value_announced,
                release,
                begun,
            } => {
                if !begun {
                    let header = context
                        .etf_native_record_header(root)?
                        .ok_or(YieldingResumeFailure::Projection)?;
                    let event = Event::BeginNativeRecord {
                        module: header.module,
                        name: header.name,
                        is_exported: header.is_exported,
                        field_count: header.field_names.len(),
                    };
                    let names = header.field_names;
                    let result = Self::push_encode_event(stream, event);
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            None
                        } else {
                            Some(names)
                        },
                        field_next,
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                let names = field_names
                    .as_ref()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                if let Some(field) = names.get(field_next) {
                    let result = Self::push_encode_event(
                        stream,
                        Event::NativeRecordField {
                            atom: field.clone(),
                        },
                    );
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            field_next
                        } else {
                            field_next + 1
                        },
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun,
                    });
                    return Ok(result);
                }
                if let Some(field) = names.get(value_next).cloned() {
                    let child = if let Some(value_root) = value_root {
                        value_root
                    } else {
                        match context.retain_etf_native_record_value(root, &field) {
                            Ok(value_root) => value_root,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::NativeRecord {
                                    root,
                                    field_names,
                                    field_next,
                                    value_next,
                                    value_root: None,
                                    value_announced,
                                    release,
                                    begun,
                                });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    if !value_announced {
                        let result = Self::push_encode_event(stream, Event::NativeRecordValue);
                        frames.push(SelectedEtfEncodeFrame::NativeRecord {
                            root,
                            field_names,
                            field_next,
                            value_next,
                            value_root: Some(child),
                            value_announced: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                            release,
                            begun,
                        });
                        return Ok(result);
                    }
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next,
                        value_next: value_next + 1,
                        value_root: None,
                        value_announced: false,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next,
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::ListScan {
                cursor,
                mut values,
                mut byte_list,
            } => {
                if values.try_reserve(1).is_err() {
                    frames.push(SelectedEtfEncodeFrame::ListScan {
                        cursor,
                        values,
                        byte_list,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Retry);
                }
                match context.pop_list_root(cursor)? {
                    YieldingListCell::Cons { head } => {
                        byte_list &= context
                            .small_integer(head)?
                            .is_some_and(|value| (0..=255).contains(&value));
                        values.push(head);
                        frames.push(SelectedEtfEncodeFrame::ListScan {
                            cursor,
                            values,
                            byte_list,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                    YieldingListCell::Nil => {
                        context.release_root(cursor)?;
                        let string = byte_list && values.len() <= u16::MAX as usize;
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next: 0,
                            tail: None,
                            byte_list: string,
                            begun: false,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                    YieldingListCell::Improper => {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next: 0,
                            tail: Some(cursor),
                            byte_list: false,
                            begun: false,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                }
            }
            SelectedEtfEncodeFrame::ListEmit {
                values,
                next,
                tail,
                byte_list,
                begun,
            } => {
                if !begun {
                    let event = if byte_list {
                        Event::BeginString {
                            byte_len: values.len(),
                        }
                    } else {
                        Event::BeginList {
                            length: values.len(),
                        }
                    };
                    let result = Self::push_encode_event(stream, event);
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next,
                        tail,
                        byte_list,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if byte_list && next < values.len() {
                    let end = (next + 256).min(values.len());
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(end - next).is_err() {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next,
                            tail,
                            byte_list,
                            begun,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Retry);
                    }
                    for root in &values[next..end] {
                        let value = context
                            .small_integer(*root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        bytes.push(
                            u8::try_from(value).map_err(|_| YieldingResumeFailure::Projection)?,
                        );
                    }
                    let result = Self::push_encode_event(
                        stream,
                        Event::StringChunk(bytes.into_boxed_slice()),
                    );
                    if !matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        for root in &values[next..end] {
                            context.release_root(*root)?;
                        }
                    }
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            next
                        } else {
                            end
                        },
                        tail,
                        byte_list,
                        begun,
                    });
                    return Ok(result);
                }
                if !byte_list && next < values.len() {
                    let root = values[next];
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next: next + 1,
                        tail,
                        byte_list,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                if !byte_list {
                    if let Some(tail) = tail {
                        frames.push(SelectedEtfEncodeFrame::End);
                        frames.push(SelectedEtfEncodeFrame::Value {
                            root: tail,
                            release: true,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    let result = Self::push_encode_event(stream, Event::Nil);
                    if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next,
                            tail,
                            byte_list,
                            begun,
                        });
                    } else {
                        frames.push(SelectedEtfEncodeFrame::End);
                    }
                    return Ok(result);
                }
                Ok(Self::push_encode_event(stream, Event::EndString))
            }
            SelectedEtfEncodeFrame::End => Ok(Self::push_encode_event(stream, Event::End)),
            SelectedEtfEncodeFrame::EndRoot { root, release } => {
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::EndRoot { root, release });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
        }
    }

    fn retain_option_tuple_children(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if self.option_key.is_none() {
            match context.retain_tuple_element(option, 0) {
                Ok(root) => self.option_key = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Pending);
                }
                Err(error) => return Err(error),
            }
        }
        if self.option_value.is_none() {
            match context.retain_tuple_element(option, 1) {
                Ok(root) => self.option_value = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Pending);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn clear_option_roots(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(root) = self.option_key.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option_value.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option.take() {
            context.release_root(root)?;
        }
        Ok(())
    }

    fn parse_encode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "compressed" => self.encode.compression = Some(6),
                "deterministic" => self.encode.deterministic = true,
                "local" => self.encode.local = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Pending {
            return Ok(SelectedEtfOptionStep::Pending);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("compressed", level @ 0..=9) => self.encode.compression = Some(level as u8),
            ("minor_version", 0) => self.encode.minor_version = YieldingEtfMinorVersion::V0,
            ("minor_version", 1) => self.encode.minor_version = YieldingEtfMinorVersion::V1,
            ("minor_version", 2) => self.encode.minor_version = YieldingEtfMinorVersion::V2,
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_decode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "safe" => self.decode.safe = true,
                "used" => self.decode.used = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if !dream_extensions_enabled() || context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Pending {
            return Ok(SelectedEtfOptionStep::Pending);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("max_term_depth", value) if value > 0 && value <= i64::from(u32::MAX) => {
                self.decode.max_term_depth = value as u32;
            }
            ("max_term_size", value) if value > 0 => match usize::try_from(value) {
                Ok(value) => self.decode.max_term_size = value,
                Err(_) => return Ok(SelectedEtfOptionStep::Badarg),
            },
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_one_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        let Some(cursor) = self.options else {
            return Ok(SelectedEtfOptionStep::Ready);
        };
        if self.option.is_none() {
            match context.pop_list_root(cursor)? {
                YieldingListCell::Cons { head } => self.option = Some(head),
                YieldingListCell::Nil => {
                    context.release_root(cursor)?;
                    self.options = None;
                    if self.encode.deterministic && self.encode.local {
                        return Ok(SelectedEtfOptionStep::Badarg);
                    }
                    return Ok(SelectedEtfOptionStep::Ready);
                }
                YieldingListCell::Improper => return Ok(SelectedEtfOptionStep::Badarg),
            }
        }
        let option = self.option.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let step = match self.purpose {
            SelectedEtfPurpose::Encode | SelectedEtfPurpose::ExternalSize => {
                self.parse_encode_option(context, option)?
            }
            SelectedEtfPurpose::Decode => self.parse_decode_option(context, option)?,
        };
        if step == SelectedEtfOptionStep::Ready {
            self.clear_option_roots(context)?;
            Ok(SelectedEtfOptionStep::Pending)
        } else {
            Ok(step)
        }
    }

    fn reductions_for(&mut self, work: usize, per_reduction: usize, semantic: bool) -> u32 {
        let remainder = if semantic {
            &mut self.semantic_remainder
        } else {
            &mut self.byte_remainder
        };
        let total = remainder.saturating_add(work);
        let reductions = total / per_reduction;
        *remainder = total % per_reduction;
        u32::try_from(reductions).unwrap_or(u32::MAX)
    }

    fn raise_system_limit(
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        context.raise_system_limit()
    }

    fn raise_bad_option(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        match self.purpose {
            SelectedEtfPurpose::Encode | SelectedEtfPurpose::ExternalSize => context.raise_badarg(),
            SelectedEtfPurpose::Decode => context.raise_badopt(),
        }
    }

    fn start_encode(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfRuntime, SelectedEtfEncodeAdvance> {
        let minor = match self.encode.minor_version {
            YieldingEtfMinorVersion::V0 => dreamvm_etf::SelectedEtfMinorVersion::V0,
            YieldingEtfMinorVersion::V1 => dreamvm_etf::SelectedEtfMinorVersion::V1,
            YieldingEtfMinorVersion::V2 => dreamvm_etf::SelectedEtfMinorVersion::V2,
        };
        let compression = self.encode.compression.map_or(
            dreamvm_etf::SelectedEtfCompression::Disabled,
            dreamvm_etf::SelectedEtfCompression::Level,
        );
        let local = if self.encode.local {
            Some(
                context
                    .etf_identity_domain()
                    .map_err(|_| SelectedEtfEncodeAdvance::SystemLimit)?,
            )
        } else {
            None
        };
        let options = dreamvm_etf::SelectedEtfEncodeOptions::new(
            minor,
            self.encode.deterministic,
            local,
            compression,
        )
        .map_err(|error| match error {
            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                SelectedEtfEncodeAdvance::SystemLimit
            }
            dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_) => SelectedEtfEncodeAdvance::Badopt,
            dreamvm_etf::SelectedEtfEncodeFailure::Etf(_) => SelectedEtfEncodeAdvance::Badarg,
        })?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(1)
            .map_err(|_| SelectedEtfEncodeAdvance::Retry)?;
        frames.push(SelectedEtfEncodeFrame::Value {
            root: self.source,
            release: false,
        });
        Ok(SelectedEtfRuntime::Encoding {
            stream: if matches!(self.purpose, SelectedEtfPurpose::ExternalSize) {
                dreamvm_etf::SelectedEtfEncodeStream::new_external_size(options)
            } else if self.iovec {
                dreamvm_etf::SelectedEtfEncodeStream::new_iovec(options, u32::MAX as usize)
            } else {
                dreamvm_etf::SelectedEtfEncodeStream::new(options, u32::MAX as usize)
            },
            frames,
        })
    }

    fn resume_codec(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let runtime = core::mem::replace(&mut self.runtime, SelectedEtfRuntime::New);
        match runtime {
            SelectedEtfRuntime::New => match self.purpose {
                SelectedEtfPurpose::Encode | SelectedEtfPurpose::ExternalSize => {
                    match self.start_encode(context) {
                        Ok(runtime) => {
                            self.runtime = runtime;
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        }
                        Err(SelectedEtfEncodeAdvance::Retry) => {
                            self.runtime = SelectedEtfRuntime::New;
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        }
                        Err(SelectedEtfEncodeAdvance::Badarg) => {
                            context.raise_badarg()?;
                            Ok(YieldingBifStep::Complete { reductions: 1 })
                        }
                        Err(SelectedEtfEncodeAdvance::Badopt) => {
                            self.raise_bad_option(context)?;
                            Ok(YieldingBifStep::Complete { reductions: 1 })
                        }
                        Err(SelectedEtfEncodeAdvance::SystemLimit) => {
                            Self::raise_system_limit(context)?;
                            Ok(YieldingBifStep::Complete { reductions: 1 })
                        }
                        Err(
                            SelectedEtfEncodeAdvance::Advanced(_)
                            | SelectedEtfEncodeAdvance::Complete,
                        ) => Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                SelectedEtfPurpose::Decode => {
                    let Some(len) = context.binary_len(self.source)? else {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    };
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(len).is_err() {
                        self.runtime = SelectedEtfRuntime::New;
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    // Reserve once while empty, then initialize and copy only
                    // one charged window per scheduler activation.
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: 0,
                        target_len: len,
                    };
                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                }
            },
            SelectedEtfRuntime::Encoding {
                mut stream,
                mut frames,
            } => {
                let mut work = 0usize;
                while work < SELECTED_ETF_WORK_PER_SLICE as usize {
                    let advance = Self::advance_encode_frame(
                        context,
                        &mut stream,
                        &mut frames,
                        &mut self.iovec_sources,
                    );
                    match advance? {
                        SelectedEtfEncodeAdvance::Advanced(charged) => {
                            work = work.saturating_add(charged);
                        }
                        SelectedEtfEncodeAdvance::Retry => {
                            self.runtime = SelectedEtfRuntime::Encoding { stream, frames };
                            let reductions = self.reductions_for(work, 32, true);
                            return Ok(YieldingBifStep::Yielded { reductions });
                        }
                        SelectedEtfEncodeAdvance::Complete => {
                            let completed =
                                if matches!(self.purpose, SelectedEtfPurpose::ExternalSize) {
                                    stream
                                        .finish_external_size()
                                        .map(|size| SelectedEtfRuntime::ExternalSizeReady { size })
                                } else {
                                    stream.finish().map(SelectedEtfRuntime::EncodeFinish)
                                };
                            match completed {
                                Ok(runtime) => {
                                    self.runtime = runtime;
                                    let reductions = self.reductions_for(work, 32, true);
                                    return Ok(YieldingBifStep::Yielded { reductions });
                                }
                                Err(
                                    dreamvm_etf::SelectedEtfEncodeFailure::Capacity
                                    | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                                    | dreamvm_etf::SelectedEtfEncodeFailure::Compression,
                                ) => Self::raise_system_limit(context)?,
                                Err(_) => context.raise_badarg()?,
                            }
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                        SelectedEtfEncodeAdvance::Badarg => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                        SelectedEtfEncodeAdvance::Badopt => {
                            self.raise_bad_option(context)?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                        SelectedEtfEncodeAdvance::SystemLimit => {
                            Self::raise_system_limit(context)?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                    }
                }
                self.runtime = SelectedEtfRuntime::Encoding { stream, frames };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(work, 32, true),
                })
            }
            SelectedEtfRuntime::EncodeFinish(session) => {
                match session.resume(SELECTED_ETF_WORK_PER_SLICE as usize * 8) {
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        self.runtime = SelectedEtfRuntime::EncodeFinish(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 256, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Ready {
                        encoded,
                        work_charged,
                    } => {
                        let (bytes, magic, segments) = encoded.into_buffered_iovec_parts();
                        self.iovec_segments = segments;
                        self.runtime = match bytes {
                            dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) => {
                                SelectedEtfRuntime::EncodeBufferReady {
                                    bytes,
                                    magic: Some(magic),
                                }
                            }
                            dreamvm_etf::SelectedEtfEncodedBytes::Chunks(chunks) => {
                                SelectedEtfRuntime::EncodeReady {
                                    chunks: chunks.into(),
                                    magic: Some(magic),
                                    next: 0,
                                    total: 0,
                                }
                            }
                        };
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 256, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        match error {
                            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
                            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                                Self::raise_system_limit(context)?
                            }
                            _ => context.raise_badarg()?,
                        }
                        Ok(YieldingBifStep::Complete {
                            reductions: self.reductions_for(work_charged, 256, false).max(1),
                        })
                    }
                }
            }
            SelectedEtfRuntime::ExternalSizeReady { size } => {
                // Counted traversal is complete. Retain only its scalar across
                // destination refusal, without encoding or recharging it.
                self.runtime = SelectedEtfRuntime::ExternalSizeReady { size };
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.integer_from_magnitude(false, &[size as u64])?;
                    builder.select_result(value)
                });
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        Self::raise_system_limit(context)?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            SelectedEtfRuntime::EncodeBufferReady { bytes, magic } => {
                // The lower stage has already admitted and filled this buffer.
                // Preserve the former version/body measurement charge and yield.
                self.runtime = SelectedEtfRuntime::EncodeBufferFlatten {
                    bytes,
                    magic,
                    offset: 0,
                };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(2, 32, true).max(1),
                })
            }
            SelectedEtfRuntime::EncodeBufferFlatten {
                bytes,
                magic,
                mut offset,
            } => {
                // Account the same logical consumer slices without copying a
                // complete version-prefixed buffer into another allocation.
                let copied = (bytes.len() - offset).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                offset += copied;
                self.runtime = if offset == bytes.len() {
                    SelectedEtfRuntime::EncodeTerminal { bytes, magic }
                } else {
                    SelectedEtfRuntime::EncodeBufferFlatten {
                        bytes,
                        magic,
                        offset,
                    }
                };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(copied, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeReady {
                chunks,
                magic,
                mut next,
                mut total,
            } => {
                let mut measured = 0;
                while next < chunks.len() && measured < SELECTED_ETF_WORK_PER_SLICE as usize {
                    let Some(next_total) = total.checked_add(chunks[next].len()) else {
                        self.runtime = SelectedEtfRuntime::EncodeReady {
                            chunks,
                            magic,
                            next,
                            total,
                        };
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    };
                    total = next_total;
                    next += 1;
                    measured += 1;
                }
                if next < chunks.len() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(measured, 32, true).max(1),
                    });
                }
                let mut bytes = Vec::new();
                if bytes.try_reserve_exact(total).is_err() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(measured, 32, true).max(1),
                    });
                }
                self.runtime = SelectedEtfRuntime::EncodeFlatten {
                    chunks,
                    magic,
                    bytes,
                    chunk_offset: 0,
                };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(measured, 32, true).max(1),
                })
            }
            SelectedEtfRuntime::EncodeFlatten {
                mut chunks,
                magic,
                mut bytes,
                mut chunk_offset,
            } => {
                let mut copied = 0;
                let mut visited = 0;
                let byte_budget = SELECTED_ETF_WORK_PER_SLICE as usize * 128;
                while !chunks.is_empty()
                    && copied < byte_budget
                    && visited < SELECTED_ETF_WORK_PER_SLICE as usize
                {
                    let chunk = chunks.front().expect("nonempty encoded chunk queue");
                    let take = (chunk.len() - chunk_offset).min(byte_budget - copied);
                    let end = chunk_offset + take;
                    bytes.extend_from_slice(&chunk.as_ref()[chunk_offset..end]);
                    copied += take;
                    chunk_offset = end;
                    if chunk_offset == chunk.len() {
                        chunks.pop_front();
                        chunk_offset = 0;
                        visited += 1;
                    }
                }
                if chunks.is_empty() {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                } else {
                    self.runtime = SelectedEtfRuntime::EncodeFlatten {
                        chunks,
                        magic,
                        bytes,
                        chunk_offset,
                    };
                }
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(copied, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeTerminal { bytes, mut magic } => {
                if let Some(cursor) = magic.take() {
                    match cursor.take_next() {
                        dreamvm_etf::SelectedEtfMagicSaveStep::Complete => {}
                        dreamvm_etf::SelectedEtfMagicSaveStep::Request { request, remaining } => {
                            let (reference, payload) = request.into_parts();
                            self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                                bytes,
                                reference,
                                payload,
                                remaining,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                    }
                }
                if self.iovec && !self.iovec_segments.is_empty() {
                    let parts = match context.retain_etf_nil_root() {
                        Ok(parts) => parts,
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                        Err(error) => return Err(error),
                    };
                    self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                        bytes,
                        parts,
                        copied: Vec::new(),
                        next_segment: 0,
                        segment_offset: 0,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions: 1 });
                }
                let mut copy = Vec::new();
                if with_current_category(AllocationCategory::Binary, || {
                    copy.try_reserve_exact(bytes.len())
                })
                .is_err()
                {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                    return Ok(YieldingBifStep::Yielded { reductions: 1 });
                }
                self.runtime = SelectedEtfRuntime::EncodeTerminalCopy {
                    bytes,
                    copy,
                    copied: 0,
                };
                Ok(YieldingBifStep::Yielded { reductions: 1 })
            }
            SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                bytes,
                parts,
                mut copied,
                mut next_segment,
                mut segment_offset,
            } => {
                if next_segment == self.iovec_segments.len() {
                    let remaining_copied = copied.len();
                    return match dreamvm_term::PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes(copied) {
                        Ok(copied_source) => {
                            self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                parts,
                                next_segment,
                                copied_source,
                                remaining_copied,
                            };
                            Ok(YieldingBifStep::Yielded { reductions: 1 })
                        }
                        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                            self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                                bytes,
                                parts,
                                copied: Vec::new(),
                                next_segment: 0,
                                segment_offset: 0,
                            };
                            Ok(YieldingBifStep::Yielded { reductions: 1 })
                        }
                        Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                            self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                                bytes,
                                parts,
                                copied: Vec::new(),
                                next_segment: 0,
                                segment_offset: 0,
                            };
                            match Self::raise_system_limit(context) {
                                Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                                Err(
                                    YieldingResumeFailure::Allocation
                                    | YieldingResumeFailure::Build
                                    | YieldingResumeFailure::RootInventory,
                                ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                                Err(error) => Err(error),
                            }
                        }
                        Err(_) => Err(YieldingResumeFailure::BackendInvariant),
                    };
                }
                let segment = *self
                    .iovec_segments
                    .get(next_segment)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let work = match segment {
                    dreamvm_etf::SelectedEtfIovecSegment::Copied { start, len } => {
                        let end = start
                            .checked_add(len)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let source = bytes
                            .get(start..end)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        if segment_offset > len {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                        let take =
                            (len - segment_offset).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                        if with_current_category(AllocationCategory::Binary, || {
                            copied.try_reserve_exact(take)
                        })
                        .is_err()
                        {
                            self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                                bytes,
                                parts,
                                copied,
                                next_segment,
                                segment_offset,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                        copied.extend_from_slice(&source[segment_offset..segment_offset + take]);
                        segment_offset += take;
                        if segment_offset == len {
                            next_segment += 1;
                            segment_offset = 0;
                        }
                        take
                    }
                    dreamvm_etf::SelectedEtfIovecSegment::Scattered { .. } => {
                        next_segment += 1;
                        1
                    }
                };
                self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                    bytes,
                    parts,
                    copied,
                    next_segment,
                    segment_offset,
                };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(work, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeIovecBuild {
                parts,
                next_segment,
                copied_source,
                remaining_copied,
            } => {
                if next_segment == 0 {
                    if remaining_copied != 0 {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    return match context.return_root(parts) {
                        Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                parts,
                                next_segment,
                                copied_source,
                                remaining_copied,
                            };
                            Ok(YieldingBifStep::Yielded { reductions: 1 })
                        }
                        Err(error) => Err(error),
                    };
                }
                let segment = *self
                    .iovec_segments
                    .get(next_segment - 1)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                match segment {
                    dreamvm_etf::SelectedEtfIovecSegment::Copied { len, .. } => {
                        let offset = remaining_copied
                            .checked_sub(len)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let result = context.replace_root(parts, &[parts], |builder, roots| {
                            let tail = builder.existing(roots.first().ok_or(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            )?)?;
                            let head =
                                builder.etf_iovec_copied_window(&copied_source, offset, len)?;
                            let list = builder.cons(head, tail)?;
                            builder.select_result(list)
                        });
                        match result {
                            Ok(()) => {
                                self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                    parts,
                                    next_segment: next_segment - 1,
                                    copied_source,
                                    remaining_copied: offset,
                                };
                                Ok(YieldingBifStep::Yielded { reductions: 1 })
                            }
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => {
                                self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                    parts,
                                    next_segment,
                                    copied_source,
                                    remaining_copied,
                                };
                                Ok(YieldingBifStep::Yielded { reductions: 1 })
                            }
                            Err(error) => Err(error),
                        }
                    }
                    dreamvm_etf::SelectedEtfIovecSegment::Scattered {
                        len, source_index, ..
                    } => {
                        let scattered = self
                            .iovec_sources
                            .get(source_index)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        if scattered.whole_binary {
                            let result = context.replace_root(
                                parts,
                                &[parts, scattered.root],
                                |builder, roots| {
                                    let tail = builder.existing(roots.get(0).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?;
                                    let head = builder.existing(roots.get(1).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?;
                                    let list = builder.cons(head, tail)?;
                                    builder.select_result(list)
                                },
                            );
                            return match result {
                                Ok(()) => {
                                    self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                        parts,
                                        next_segment: next_segment - 1,
                                        copied_source,
                                        remaining_copied,
                                    };
                                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                                }
                                Err(
                                    YieldingResumeFailure::Allocation
                                    | YieldingResumeFailure::Build
                                    | YieldingResumeFailure::RootInventory,
                                ) => {
                                    self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                        parts,
                                        next_segment,
                                        copied_source,
                                        remaining_copied,
                                    };
                                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                                }
                                Err(error) => Err(error),
                            };
                        }
                        let bit_len = u64::try_from(len)
                            .ok()
                            .and_then(|len| len.checked_mul(8))
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let value = dreamvm_term::PreparedResidentBinaryMatchValue::Binary {
                            bit_start: scattered.source.bit_position(),
                            bit_len,
                        };
                        let result = context.replace_root(parts, &[parts], |builder, roots| {
                            let tail = builder.existing(roots.first().ok_or(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            )?)?;
                            let head = builder.binary_match_value(&scattered.source, &value)?;
                            let list = builder.cons(head, tail)?;
                            builder.select_result(list)
                        });
                        match result {
                            Ok(()) => {
                                self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                    parts,
                                    next_segment: next_segment - 1,
                                    copied_source,
                                    remaining_copied,
                                };
                                Ok(YieldingBifStep::Yielded { reductions: 1 })
                            }
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => {
                                self.runtime = SelectedEtfRuntime::EncodeIovecBuild {
                                    parts,
                                    next_segment,
                                    copied_source,
                                    remaining_copied,
                                };
                                Ok(YieldingBifStep::Yielded { reductions: 1 })
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
            }
            SelectedEtfRuntime::EncodeTerminalCopy {
                bytes,
                mut copy,
                copied,
            } => {
                let take = (bytes.len() - copied).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                let end = copied + take;
                copy.extend_from_slice(&bytes[copied..end]);
                if end == bytes.len() {
                    self.runtime = SelectedEtfRuntime::EncodeInstall { bytes, copy };
                } else {
                    self.runtime = SelectedEtfRuntime::EncodeTerminalCopy {
                        bytes,
                        copy,
                        copied: end,
                    };
                }
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(take, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeInstall { bytes, copy } => {
                let iovec = self.iovec;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                    if iovec {
                        let nil = builder.nil()?;
                        let list = builder.cons(binary, nil)?;
                        builder.select_result(list)
                    } else {
                        builder.select_result(binary)
                    }
                });
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            SelectedEtfRuntime::EncodeMagicSave {
                bytes,
                reference,
                payload,
                remaining,
            } => match context.save_etf_magic_reference(&reference, &payload) {
                Ok(true) => {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal {
                        bytes,
                        magic: Some(remaining),
                    };
                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                }
                Ok(false) => {
                    self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                        bytes,
                        reference,
                        payload,
                        remaining,
                    };
                    match context.raise_badarg() {
                        Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => {
                    self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                        bytes,
                        reference,
                        payload,
                        remaining,
                    };
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        Ok(YieldingBifStep::Yielded { reductions: 1 })
                    } else {
                        Err(error)
                    }
                }
            },
            SelectedEtfRuntime::DecodeCopy {
                mut bytes,
                copied,
                target_len,
            } => {
                let take = (target_len - copied).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                let end = copied + take;
                bytes.resize(end, 0);
                if take != 0 {
                    match context.copy_binary_window(self.source, copied, &mut bytes[copied..end]) {
                        Ok(true) => {}
                        Ok(false) => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete { reductions: 1 });
                        }
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            self.runtime = SelectedEtfRuntime::DecodeCopy {
                                bytes,
                                copied,
                                target_len,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                        Err(error) => return Err(error),
                    }
                }
                let reductions = self.reductions_for(take, 128, false);
                if end < target_len {
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: end,
                        target_len,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions });
                }
                let domain = context.etf_identity_domain()?;
                let options =
                    dreamvm_etf::SelectedEtfDecodeOptions::new(self.decode.safe, self.decode.used);
                // Every decoded term consumes at least one ETF byte. Bound
                // term count by the same first-term byte envelope instead of
                // rejecting valid, compact lists at an unrelated node count.
                let limits = dreamvm_etf::SelectedEtfTermBuildLimits::new(
                    self.decode.max_term_size,
                    32 * 1024 * 1024,
                );
                let decode_limits = dreamvm_etf::DecodeLimits {
                    max_depth: self.decode.max_term_depth,
                    max_size_bytes: self.decode.max_term_size,
                };
                self.runtime = SelectedEtfRuntime::Decoding(
                    dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
                        bytes.into_boxed_slice(),
                        options,
                        domain,
                        limits,
                        decode_limits,
                    ),
                );
                Ok(YieldingBifStep::Yielded { reductions })
            }
            SelectedEtfRuntime::Decoding(session) => {
                match session.resume(SELECTED_ETF_WORK_PER_SLICE as usize * 128) {
                    dreamvm_etf::SelectedEtfDecodeProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::NeedEffect {
                        request,
                        work_charged,
                    } => {
                        use dreamvm_etf::{
                            SelectedEtfDecodeAdmission as Admission,
                            SelectedEtfDecodeEffect as Effect,
                            SelectedEtfDecodeEffectResolution as Resolution,
                        };
                        let resolution = match request.effect() {
                            Effect::Atom { atom, admission } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                if context.resolve_etf_atom(atom, admission)? {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::Export {
                                module,
                                function,
                                arity,
                                admission,
                            } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                // OTP's safe EXPORT_EXT accepts a builtin
                                // without a loaded code-index entry. Match
                                // the NIF adapter before querying the
                                // separate active-export registry.
                                if crate::process::is_builtin_atoms(module, function, *arity)
                                    || context
                                        .resolve_etf_export(module, function, *arity, admission)?
                                {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::RecoverMagic { reference } => {
                                Resolution::Recovered(context.recover_etf_magic(reference)?)
                            }
                        };
                        let session = request
                            .resolve(resolution)
                            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Ready {
                        decoded,
                        work_charged,
                    } => {
                        let (recipe, _) = decoded.into_parts();
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        match error {
                            dreamvm_etf::SelectedEtfDecodeFailure::Badarg(_) => {
                                context.raise_badarg()?
                            }
                            dreamvm_etf::SelectedEtfDecodeFailure::SystemLimit
                            | dreamvm_etf::SelectedEtfDecodeFailure::Capacity => {
                                Self::raise_system_limit(context)?
                            }
                        }
                        Ok(YieldingBifStep::Complete {
                            reductions: self.reductions_for(work_charged, 128, false).max(1),
                        })
                    }
                }
            }
            SelectedEtfRuntime::DecodeReady {
                recipe,
                mut session,
            } => {
                // Diagnostic: compile a bounded recipe through the existing
                // whole-plan builder. Slice fairness and exact debit need
                // separate qualification; effects and installation stay original.
                let prepared = if let Ok(work) = recipe.compilation_work()
                    && work <= 64 * 1024
                {
                    recipe.prepare_plan().map(|plan| (Some(plan), work))
                } else {
                    recipe.resume_plan_session(&mut session, SELECTED_ETF_WORK_PER_SLICE as usize)
                };
                let (plan, work) = match prepared {
                    Ok(progress) => progress,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(_) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return match context.raise_badarg() {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    }
                };
                let Some(plan) = plan else {
                    self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(work, 32, true).max(1),
                    });
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete {
                    reductions: self.reductions_for(work, 32, true).max(1),
                })
            }
        }
    }
}

impl YieldingBifContinuation for SelectedEtfContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let base_reductions = u32::from(core::mem::take(&mut self.base_reduction_pending));
        if self.options.is_some() {
            match self.parse_one_option(context)? {
                SelectedEtfOptionStep::Pending => {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: base_reductions,
                    });
                }
                SelectedEtfOptionStep::Badarg => {
                    self.raise_bad_option(context)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: base_reductions.max(1),
                    });
                }
                SelectedEtfOptionStep::Ready => {}
            }
        }
        let step = self.resume_codec(context)?;
        Ok(match step {
            YieldingBifStep::Yielded { reductions } => YieldingBifStep::Yielded {
                reductions: reductions.saturating_add(base_reductions),
            },
            YieldingBifStep::Complete { reductions } => YieldingBifStep::Complete {
                reductions: reductions.saturating_add(base_reductions),
            },
            YieldingBifStep::Trap { future, reductions } => YieldingBifStep::Trap {
                future,
                reductions: reductions.saturating_add(base_reductions),
            },
            YieldingBifStep::DisplayStringTrap { .. } | YieldingBifStep::RegexTrap { .. } => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
        })
    }
}

fn start_selected_etf(purpose: SelectedEtfPurpose, has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose,
        has_options,
        iovec: false,
    })
}

fn start_selected_iovec(has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose: SelectedEtfPurpose::Encode,
        has_options,
        iovec: true,
    })
}

/// Size the uncompressed ETF encoding through the same rooted stream used by
/// `term_to_binary/1`. The continuation retains no completed binary and does
/// not publish magic-reference state.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "external_size",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_external_size_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::ExternalSize,
        false,
    ))
}

/// Validate term-to-binary options, then size the uncompressed ETF form.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "external_size",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_external_size_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::ExternalSize,
        true,
    ))
}

/// Selected `erlang:term_to_binary/1` through the resident yielding owner.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(bytes) = crate::borrowed_etf_spike::try_encode(args) {
        return call.return_binary(args, bytes).unwrap_or_else(|rejection| {
            call.raise(crate::arith::selected_install_exception(rejection))
                .expect("one borrowed ETF result installs one terminal")
        });
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Encode,
        false,
    ))
}

/// Selected `erlang:term_to_binary/2` through the resident yielding owner.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Encode,
        true,
    ))
}

/// Selected `erlang:binary_to_term/1` through the resident yielding owner.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Decode,
        false,
    ))
}

/// Selected `erlang:binary_to_term/2` through the resident yielding owner.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Decode,
        true,
    ))
}

// ---------------------------------------------------------------------------
// erlang:term_to_iovec/1,2
// ---------------------------------------------------------------------------
//
// OTP source: `erts/preloaded/src/erlang.erl` - `term_to_iovec/1` and
// `term_to_iovec/2` are NIF stubs (`erlang:nif_error(undefined)`). The C
// implementation can scatter large off-heap refc binaries directly into the
// iovec rather than copying them into the output binary.
//
// The selected path retains OTP's aligned refc-binary payload split, builds
// one list element per copied or scattered iov segment, and preserves the
// common backing of every copied result segment. Its LOCAL_EXT hash follows
// the segmented hash boundary used by the pinned C implementation.

/// Encode the exact source and return OTP's segmented iovec in the caller.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(false))
}

/// The options variant retains the selected encoder's bounded traversal and
/// exact output bytes. OTP rejects the `iovec` atom in this BIF's options.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(true))
}

// ---------------------------------------------------------------------------
// Rustler NIF compatibility safe-export walk
// ---------------------------------------------------------------------------

enum NifCallDocumentWork<'a> {
    Visit(&'a erly_etf::Term, Option<NifLoadTermNodeId>),
    List {
        elements: &'a [erly_etf::Term],
        index: usize,
        tail: &'a erly_etf::Term,
        parent: Option<NifLoadTermNodeId>,
    },
}

fn append_nif_call_document_node(
    parts: &mut NifLoadTermDocumentParts,
    kind: NifLoadTermNodeKind,
    parent: Option<NifLoadTermNodeId>,
) -> Option<NifLoadTermNodeId> {
    parts.nodes.try_reserve(1).ok()?;
    let node = NifLoadTermNodeId(parts.nodes.len());
    parts.nodes.push(NifLoadTermNode {
        kind,
        parent,
        first_child: None,
        last_child: None,
        next_sibling: None,
    });
    if let Some(parent) = parent {
        let previous = parts.nodes.get(parent.0)?.last_child;
        if let Some(previous) = previous {
            parts.nodes.get_mut(previous.0)?.next_sibling = Some(node);
        } else {
            parts.nodes.get_mut(parent.0)?.first_child = Some(node);
        }
        parts.nodes.get_mut(parent.0)?.last_child = Some(node);
    } else if parts.nodes.len() == 1 {
        parts.root = node;
    } else {
        return None;
    }
    Some(node)
}

fn extend_nif_call_document_bytes(storage: &mut Vec<u8>, bytes: &[u8]) -> Option<NifLoadTermRange> {
    let start = storage.len();
    storage.try_reserve_exact(bytes.len()).ok()?;
    storage.extend_from_slice(bytes);
    Some(NifLoadTermRange::new(start, storage.len()))
}

fn build_nif_call_document(
    source: &erly_etf::Term,
    identity_domain: &VmIdentityDomain,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Option<Arc<NifCallTermDocument>> {
    let mut native_record_atom_indices = Vec::new();
    let mut parts = NifLoadTermDocumentParts {
        nodes: Vec::new(),
        root: NifLoadTermNodeId(0),
        limbs: Vec::new(),
        bytes: Vec::new(),
        native_field_names: Vec::new(),
    };
    let mut work = vec![NifCallDocumentWork::Visit(source, None)];
    while let Some(step) = work.pop() {
        match step {
            NifCallDocumentWork::List {
                elements,
                index,
                tail,
                parent,
            } => {
                if index == elements.len() {
                    work.try_reserve(1).ok()?;
                    work.push(NifCallDocumentWork::Visit(tail, parent));
                    continue;
                }
                let node =
                    append_nif_call_document_node(&mut parts, NifLoadTermNodeKind::Cons, parent)?;
                work.try_reserve(2).ok()?;
                work.push(NifCallDocumentWork::List {
                    elements,
                    index: index + 1,
                    tail,
                    parent: Some(node),
                });
                work.push(NifCallDocumentWork::Visit(&elements[index], Some(node)));
            }
            NifCallDocumentWork::Visit(term, parent) => match term {
                erly_etf::Term::SmallInteger(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Small(i64::from(*value)),
                        parent,
                    )?;
                }
                erly_etf::Term::Integer(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Small(i64::from(*value)),
                        parent,
                    )?;
                }
                erly_etf::Term::BigInt(value) => {
                    let sign = match value.sign {
                        erly_etf::Sign::Positive => num_bigint::Sign::Plus,
                        erly_etf::Sign::Negative => num_bigint::Sign::Minus,
                    };
                    let value = num_bigint::BigInt::from_bytes_le(sign, &value.digits);
                    if let Some(value) = value.to_i64() {
                        append_nif_call_document_node(
                            &mut parts,
                            NifLoadTermNodeKind::Small(value),
                            parent,
                        )?;
                    } else {
                        let (sign, limbs) = value.to_u64_digits();
                        let start = parts.limbs.len();
                        parts.limbs.try_reserve_exact(limbs.len()).ok()?;
                        parts.limbs.extend(limbs);
                        let end = parts.limbs.len();
                        append_nif_call_document_node(
                            &mut parts,
                            NifLoadTermNodeKind::BigInt {
                                sign: if matches!(sign, num_bigint::Sign::Minus) {
                                    NifLoadBigIntSign::Negative
                                } else {
                                    NifLoadBigIntSign::Positive
                                },
                                limbs: NifLoadTermRange::new(start, end),
                            },
                            parent,
                        )?;
                    }
                }
                erly_etf::Term::Float(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Float(value.value().to_bits()),
                        parent,
                    )?;
                }
                erly_etf::Term::Atom(atom) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Atom(atom.clone()),
                        parent,
                    )?;
                }
                erly_etf::Term::Tuple(fields) => {
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Tuple {
                            arity: fields.len(),
                        },
                        parent,
                    )?;
                    work.try_reserve(fields.len()).ok()?;
                    work.extend(
                        fields
                            .iter()
                            .rev()
                            .map(|field| NifCallDocumentWork::Visit(field, Some(node))),
                    );
                }
                erly_etf::Term::Nil => {
                    append_nif_call_document_node(&mut parts, NifLoadTermNodeKind::Nil, parent)?;
                }
                erly_etf::Term::List { elements, tail } => {
                    work.try_reserve(1).ok()?;
                    work.push(NifCallDocumentWork::List {
                        elements,
                        index: 0,
                        tail,
                        parent,
                    });
                }
                erly_etf::Term::Binary(bytes) => {
                    let range = extend_nif_call_document_bytes(&mut parts.bytes, bytes)?;
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Binary {
                            bytes: range,
                            bit_len: u64::try_from(bytes.len()).ok()?.checked_mul(8)?,
                        },
                        parent,
                    )?;
                }
                erly_etf::Term::BitBinary(binary) => {
                    let bytes = binary.bytes();
                    let range = extend_nif_call_document_bytes(&mut parts.bytes, bytes)?;
                    let bit_len = if bytes.is_empty() {
                        0
                    } else {
                        u64::try_from(bytes.len() - 1)
                            .ok()?
                            .checked_mul(8)?
                            .checked_add(u64::from(binary.bits_in_last_byte()))?
                    };
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Binary {
                            bytes: range,
                            bit_len,
                        },
                        parent,
                    )?;
                }
                erly_etf::Term::Map(pairs) => {
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Map {
                            pair_count: pairs.len(),
                        },
                        parent,
                    )?;
                    work.try_reserve(pairs.len().checked_mul(2)?).ok()?;
                    for (key, value) in pairs.iter().rev() {
                        work.push(NifCallDocumentWork::Visit(value, Some(node)));
                        work.push(NifCallDocumentWork::Visit(key, Some(node)));
                    }
                }
                erly_etf::Term::NativeRecord(record) => {
                    let mut indices = Vec::new();
                    indices.try_reserve_exact(record.fields.len()).ok()?;
                    for (field, _) in &record.fields {
                        indices.push(atom_table.existing(field.as_str())?.index());
                    }
                    let field_start = parts.native_field_names.len();
                    parts
                        .native_field_names
                        .try_reserve_exact(record.fields.len())
                        .ok()?;
                    parts
                        .native_field_names
                        .extend(record.fields.iter().map(|(name, _)| name.clone()));
                    let field_end = parts.native_field_names.len();
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::NativeRecord {
                            module: record.module.clone(),
                            name: record.name.clone(),
                            is_exported: record.is_exported,
                            field_names: NifLoadTermRange::new(field_start, field_end),
                        },
                        parent,
                    )?;
                    native_record_atom_indices.try_reserve(1).ok()?;
                    native_record_atom_indices.push((node, indices));
                    work.try_reserve(record.fields.len()).ok()?;
                    work.extend(
                        record
                            .fields
                            .iter()
                            .rev()
                            .map(|(_, value)| NifCallDocumentWork::Visit(value, Some(node))),
                    );
                }
                erly_etf::Term::Pid(pid) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Pid(
                            identity_domain.classify_pid(pid.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Port(port) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Port(
                            identity_domain.classify_port(port.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Reference(reference) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Reference(
                            identity_domain.classify_ref(reference.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Export(fun) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                            kind: NifLoadFunKind::External,
                            module: fun.module.clone(),
                            function: fun.function.clone(),
                            arity: u32::from(fun.arity),
                            fun_label: u32::MAX,
                            index: 0,
                            old_index: 0,
                            old_uniq: 0,
                            new_uniq: None,
                            creator: None,
                            env_len: 0,
                        }),
                        parent,
                    )?;
                }
                erly_etf::Term::NewFun(fun) => {
                    // NEW_FUN_EXT carries a recursively decoded PID, but OTP
                    // retains only the receiving VM's init-process identity
                    // after validating that wire child. Keep the callback
                    // document aligned with the ordinary ETF decoders so its
                    // local closure is admissible in the destination heap.
                    drop(identity_domain.classify_pid(fun.pid.clone(), None).ok()?);
                    let creator = identity_domain.mint_pid(0, 0).ok()?;
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                            kind: NifLoadFunKind::Local,
                            module: fun.module.clone(),
                            function: fun.module.clone(),
                            arity: u32::from(fun.arity),
                            fun_label: u32::MAX,
                            index: fun.index,
                            old_index: fun.old_index,
                            old_uniq: u32::try_from(fun.old_uniq).ok()?,
                            new_uniq: Some(fun.uniq),
                            creator: Some(creator),
                            env_len: fun.free_vars.len(),
                        }),
                        parent,
                    )?;
                    work.try_reserve(fun.free_vars.len()).ok()?;
                    work.extend(
                        fun.free_vars
                            .iter()
                            .rev()
                            .map(|value| NifCallDocumentWork::Visit(value, Some(node))),
                    );
                }
            },
        }
    }
    let mut document = NifLoadTermDocument::from_bounded_visit(parts);
    for (node, indices) in native_record_atom_indices {
        document
            .attach_native_record_atom_indices(node, indices)
            .ok()?;
    }
    let document = Arc::new(document);
    Some(Arc::new(NifCallTermDocument::Bounded {
        node: document.root(),
        document,
    }))
}

fn admit_selected_nif_etf_prefix(
    prefix: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<()> {
    use dreamvm_etf::{
        SelectedEtfDecodeAdmission as Admission, SelectedEtfDecodeEffect as Effect,
        SelectedEtfDecodeEffectResolution as Resolution, SelectedEtfDecodeProgress as Progress,
    };

    let mut raw = Vec::new();
    raw.try_reserve_exact(prefix.len()).ok()?;
    raw.extend_from_slice(prefix);
    let mut session = dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
        raw.into_boxed_slice(),
        dreamvm_etf::SelectedEtfDecodeOptions::new(safe, false),
        identity_domain.clone(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(usize::MAX, usize::MAX),
        dreamvm_etf::DecodeLimits::default(),
    );
    loop {
        match session.resume(32 * 1024) {
            Progress::Pending { session: next, .. } => session = next,
            Progress::NeedEffect { request, .. } => {
                let resolution = match request.effect() {
                    Effect::Atom { atom, admission } => {
                        let accepted = match admission {
                            Admission::ExistingOnly | Admission::ActiveOnly => {
                                atom_table.existing(atom.as_str()).is_some()
                            }
                            Admission::Admit => atom_table.intern(atom.as_str()).is_ok(),
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::Export {
                        module,
                        function,
                        arity,
                        admission,
                    } => {
                        let accepted = if crate::process::is_builtin_atoms(module, function, *arity)
                        {
                            true
                        } else {
                            match admission {
                                Admission::ExistingOnly | Admission::ActiveOnly => export_lookup
                                    .is_some_and(|lookup| {
                                        lookup.is_etf_export_entry_active(module, function, *arity)
                                    }),
                                Admission::Admit => {
                                    if let Some(lookup) = export_lookup {
                                        lookup.stage_etf_export_entries(&[(
                                            module.clone(),
                                            function.clone(),
                                            *arity,
                                        )]);
                                    }
                                    true
                                }
                            }
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::RecoverMagic { .. } => Resolution::Recovered(None),
                };
                session = request.resolve(resolution).ok()?;
            }
            Progress::Ready { decoded, .. } => {
                return (decoded.consumed_width() == prefix.len()).then_some(());
            }
            Progress::Failed { .. } => return None,
        }
    }
}

/// Decode one Rustler callback ETF value into an immutable selected document.
#[doc(hidden)]
pub fn decode_nif_external_term_selected(
    data: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<(Arc<NifCallTermDocument>, usize)> {
    if data.first() != Some(&131) || data.get(1) == Some(&80) {
        return None;
    }
    let prefix_len = dreamvm_etf::selected_nif_first_term_prefix_len(
        data,
        dreamvm_etf::DecodeLimits::default().max_size_bytes,
    )?;
    let prefix = &data[..prefix_len];
    admit_selected_nif_etf_prefix(prefix, safe, atom_table, export_lookup, identity_domain)?;
    let decoded = erly_etf::decode_with_prefix(prefix).ok()?;
    let document = build_nif_call_document(&decoded, identity_domain, atom_table)?;
    Some((document, prefix_len))
}

#[cfg(test)]
mod selected_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use erly_symbols::{Atom, Pid as ErlPid};

    fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
        bytes.push(131);
        for _ in 0..depth {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.extend_from_slice(leaf);
        bytes
    }

    #[test]
    fn selected_nif_document_conversion_is_iterative_and_normalizes_new_fun_creator() {
        const DEPTH: usize = 20_000;
        let valid = deep_unary_tuple_etf(DEPTH, &[97, 7]);
        std::thread::Builder::new()
            .name("deep-selected-nif-etf".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let atoms = AtomTable::default();
                let domain = VmIdentityDomain::new();
                let (document, used) =
                    decode_nif_external_term_selected(&valid, false, &atoms, None, &domain)
                        .expect("selected Rustler decode has no semantic depth ceiling");
                assert_eq!(used, valid.len());
                assert_eq!(document.tuple_arity(), Some(1));
            })
            .unwrap()
            .join()
            .unwrap();

        let domain = VmIdentityDomain::new();
        let creator = ErlPid::new(Atom::known("creator@callback.test"), 37, 41, 3);
        let expected = domain
            .mint_pid(0, 0)
            .expect("the receiving VM has an init pid");
        let encoded = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [7; 16],
            index: 11,
            module: Atom::known("callback_fun"),
            old_index: 13,
            old_uniq: 17,
            pid: creator,
            free_vars: Vec::new(),
        }));
        let atoms = AtomTable::default();
        let (document, used) =
            decode_nif_external_term_selected(&encoded, false, &atoms, None, &domain)
                .expect("selected Rustler decode accepts a valid NEW_FUN_EXT");
        assert_eq!(used, encoded.len());
        let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
            panic!("ETF input produces a bounded callback document")
        };
        let NifLoadTermNodeKind::Fun(header) = document.kind(*node).expect("fun root") else {
            panic!("NEW_FUN_EXT produces a fun node")
        };
        assert_eq!(header.creator.as_ref(), Some(&expected));
        assert_eq!(header.module.as_str(), "callback_fun");
        assert_eq!(header.function.as_str(), "callback_fun");
        assert_eq!(header.arity, 1);
        assert_eq!(header.fun_label, u32::MAX);
        assert_eq!(header.index, 11);
        assert_eq!(header.old_index, 13);
        assert_eq!(header.old_uniq, 17);
        assert_eq!(header.new_uniq, Some([7; 16]));
        assert_eq!(header.env_len, 0);

        // OTP accepts the complete 32-bit id of a foreign NEW_PID_EXT.
        // Its internal-pid width limit applies only to this VM's own node.
        let wide_creator = ErlPid::new(Atom::known("creator@callback.test"), 1 << 28, 0, 3);
        let creator_wire = erly_etf::encode_with_prefix(&erly_etf::Term::Pid(wide_creator.clone()));
        let wide = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 0,
            uniq: [9; 16],
            index: 1,
            module: Atom::known("callback_fun"),
            old_index: 2,
            old_uniq: 3,
            pid: wide_creator,
            free_vars: Vec::new(),
        }));
        let (wide_document, used) =
            decode_nif_external_term_selected(&wide, false, &atoms, None, &domain)
                .expect("pinned OTP accepts a wide foreign creator before init-pid normalization");
        assert_eq!(used, wide.len());
        let NifCallTermDocument::Bounded { document, node } = wide_document.as_ref() else {
            panic!("ETF input produces a bounded callback document")
        };
        let NifLoadTermNodeKind::Fun(header) = document.kind(*node).expect("wide-creator fun root")
        else {
            panic!("NEW_FUN_EXT produces a fun node")
        };
        assert_eq!(header.creator.as_ref(), Some(&expected));

        // Replace the actual creator's NEW_PID_EXT tag with NIL_EXT. OTP
        // rejects this non-pid child, even though it normalizes valid creators.
        let creator_start = wide.len() - (creator_wire.len() - 1);
        assert_eq!(wide[creator_start], 88);
        let mut malformed = wide;
        malformed[creator_start] = 106;
        assert!(
            decode_nif_external_term_selected(&malformed, false, &atoms, None, &domain).is_none(),
            "an invalid wire creator must fail before init-pid normalization"
        );
        let first = Atom::known("callback_record_first");
        let second = Atom::known("callback_record_second");
        let second_index = atoms.intern(second.as_str()).unwrap().index();
        let first_index = atoms.intern(first.as_str()).unwrap().index();
        let record = erly_etf::Term::native_record(erly_etf::NativeRecord {
            module: Atom::known("callback_record_module"),
            name: Atom::known("callback_record"),
            is_exported: true,
            fields: vec![
                (first, erly_etf::Term::Integer(7)),
                (
                    second,
                    erly_etf::Term::native_record(erly_etf::NativeRecord {
                        module: Atom::known("callback_record_module"),
                        name: Atom::known("callback_inner_record"),
                        is_exported: false,
                        fields: vec![(Atom::known("inner"), erly_etf::Term::Integer(11))],
                    }),
                ),
            ],
        });
        let encoded = erly_etf::encode_with_prefix(&record);
        let (document, used) =
            decode_nif_external_term_selected(&encoded, false, &atoms, None, &domain).unwrap();
        assert_eq!(used, encoded.len());
        let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
            panic!("decoded record document");
        };
        assert!(first_index > second_index);
        assert_eq!(
            document.native_record_atom_indices(*node),
            Some((
                [first_index, second_index].as_slice(),
                [first_index, second_index].as_slice()
            ))
        );
        assert_eq!(
            document.kind(document.child_at(*node, 0).unwrap()),
            Some(&NifLoadTermNodeKind::Small(7))
        );
        let inner = document.child_at(*node, 1).unwrap();
        let inner_index = atoms.existing("inner").unwrap().index();
        assert_eq!(
            document.native_record_atom_indices(inner),
            Some(([inner_index].as_slice(), [inner_index].as_slice()))
        );
        assert_eq!(
            document.kind(document.child_at(inner, 0).unwrap()),
            Some(&NifLoadTermNodeKind::Small(11))
        );
    }
}

#[cfg(test)]
mod nif_decode_perf {
    use super::*;
    use std::hint::black_box;

    fn assert_small(value: &NifCallTermDocument, expected: i64) {
        let NifCallTermDocument::Bounded { document, node } = value else {
            panic!("expected a selected document");
        };
        assert_eq!(
            document.kind(*node),
            Some(&NifLoadTermNodeKind::Small(expected))
        );
    }

    #[test]
    #[ignore = "fixed-work selected NIF decoder; run explicitly under pinned perf stat"]
    fn selected_nif_decode() {
        let case = std::env::var("DREAM_NIF_ETF_CASE").unwrap();
        let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
            .unwrap()
            .parse()
            .unwrap();
        assert!(iterations > 0);
        let mut parts = case.split('-');
        let shape = parts.next().unwrap();
        let width: usize = parts.next().unwrap().parse().unwrap();
        let safe = parts.next() == Some("safe");
        let mut bytes = vec![131];
        match shape {
            "binary" => {
                assert!(width > 0 && width <= 32 * 1024 * 1024 - 6);
                bytes.push(109);
                bytes.extend_from_slice(&(width as u32).to_be_bytes());
                bytes.resize(width + 6, 0x5a);
            }
            "tuple" => {
                assert!(width > 0 && width <= 65536);
                bytes.push(105);
                bytes.extend_from_slice(&(width as u32).to_be_bytes());
                for n in 0..width {
                    bytes.extend_from_slice(&[97, (n % 31) as u8]);
                }
            }
            "map" => {
                assert!(width > 0 && width <= 65536);
                bytes.push(116);
                bytes.extend_from_slice(&(width as u32).to_be_bytes());
                for n in 0..width {
                    bytes.push(98);
                    bytes.extend_from_slice(&(n as i32).to_be_bytes());
                    bytes.extend_from_slice(&[97, (n % 31) as u8]);
                }
            }
            "deep" => {
                assert!(width > 0 && width <= 20000);
                for _ in 0..width {
                    bytes.extend_from_slice(&[104, 1]);
                }
                bytes.extend_from_slice(&[97, 7]);
            }
            "small" | "suffix" => {
                assert_eq!(width, 1);
                bytes.extend_from_slice(&[97, 7]);
            }
            _ => panic!("unknown NIF decoder workload"),
        }
        let expected_used = bytes.len();
        if shape == "suffix" {
            bytes.extend([255; 65536]);
        }
        let atoms = dreamvm_atom_table::AtomTable::default();
        let domain = VmIdentityDomain::new();
        {
            let (document, used) =
                decode_nif_external_term_selected(&bytes, safe, &atoms, None, &domain).unwrap();
            assert_eq!(used, expected_used);
            match shape {
                "binary" => {
                    let payload = document.binary_bytes().unwrap();
                    assert_eq!(payload.len(), width);
                    assert!(payload.iter().all(|byte| *byte == 0x5a));
                }
                "tuple" => {
                    assert_eq!(document.tuple_arity(), Some(width));
                    for n in 0..width {
                        assert_small(&document.tuple_field(n).unwrap(), (n % 31) as i64);
                    }
                }
                "map" => {
                    assert_eq!(document.map_pair_count(), Some(width));
                    for n in 0..width {
                        let (key, value) = document.map_pair(n).unwrap();
                        assert_small(&key, n as i64);
                        assert_small(&value, (n % 31) as i64);
                    }
                }
                "deep" => {
                    let mut child = document;
                    for _ in 0..width {
                        assert_eq!(child.tuple_arity(), Some(1));
                        child = child.tuple_field(0).unwrap();
                    }
                    assert_small(&child, 7);
                }
                _ => {
                    let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
                        panic!("expected a selected document");
                    };
                    assert_eq!(document.kind(*node), Some(&NifLoadTermNodeKind::Small(7)));
                }
            }
        }
        let mut digest = 0usize;
        for _ in 0..iterations {
            let (document, used) =
                decode_nif_external_term_selected(black_box(&bytes), safe, &atoms, None, &domain)
                    .unwrap();
            digest = digest.wrapping_add(black_box(used));
            black_box(document);
        }
        println!("case={case} iterations={iterations} work_digest={digest}");
    }
}
