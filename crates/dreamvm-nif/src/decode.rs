//! Resumable and bounded term decoding states and sessions.

use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermNodeSource,
    OwnedTermVisitControl, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, Pid, Port, Ref,
    RegionSetTermBuildRejection, RetainedBinaryRange,
};
use erly_symbols::Atom;
use std::convert::Infallible;

use crate::traits::Decode;
use crate::types::{Bytes, ConvError};

/// One checked event consumed by a typed decoder.
pub type DecodeEvent = OwnedTermBoundedVisitEvent;

/// Current value event and an optional exact retained source node.
pub struct DecodeCursorValue {
    event: DecodeEvent,
    retained: Option<OwnedTerm>,
}

impl DecodeCursorValue {
    /// Borrow the current semantic event.
    pub fn event(&self) -> &DecodeEvent {
        &self.event
    }

    /// Take the exact retained node requested before its descendants were
    /// visited.
    pub fn take_retained(&mut self) -> Option<OwnedTerm> {
        self.retained.take()
    }
}

/// Progress from one pull on the existing bounded owned-term cursor.
#[must_use = "cursor progress must be consumed or resumed"]
pub enum DecodeCursorProgress {
    /// One semantic event is available through [`DecodeCursor::current`].
    Value {
        /// Work charged to obtain this event.
        work_charged: usize,
    },
    /// One internal cursor operation completed without an event.
    Pending {
        /// Work charged by this pull.
        work_charged: usize,
    },
    /// The source work stack needs this total capacity before it can continue.
    NeedCapacity {
        /// Work charged before requesting capacity.
        work_charged: usize,
        /// Required total work-stack capacity.
        required: usize,
    },
    /// The complete semantic event stream is exhausted.
    Ready {
        /// Work charged by this pull.
        work_charged: usize,
    },
    /// Source projection rejected while preserving the original owner.
    Failed {
        /// Exact projection failure.
        rejection: OwnedDecodeRejection,
        /// Work charged before failure.
        work_charged: usize,
    },
}

struct PullOneVisitor {
    mode: PullOneMode,
    node: Option<OwnedTermNodeSource>,
    event: Option<DecodeEvent>,
}

#[derive(Clone, Copy)]
enum PullOneMode {
    Project,
    Retain,
    Skip,
}

impl OwnedTermBoundedVisitor for PullOneVisitor {
    type Error = Infallible;

    fn visit(&mut self, event: DecodeEvent) -> Result<(), Self::Error> {
        self.event = Some(event);
        Ok(())
    }

    fn visit_with_control(
        &mut self,
        event: DecodeEvent,
    ) -> Result<OwnedTermVisitControl, Self::Error> {
        self.visit(event)?;
        Ok(match self.mode {
            PullOneMode::Skip => OwnedTermVisitControl::SkipCurrentSubtree,
            PullOneMode::Retain if self.node.is_some() => OwnedTermVisitControl::SkipCurrentSubtree,
            PullOneMode::Project | PullOneMode::Retain => OwnedTermVisitControl::Continue,
        })
    }

    fn retain_owned_nodes(&self) -> bool {
        matches!(self.mode, PullOneMode::Retain)
    }

    fn visit_owned_node(&mut self, node: OwnedTermNodeSource) -> Result<(), Self::Error> {
        self.node = Some(node);
        Ok(())
    }
}

/// Pull adapter over the source-owning term cursor.
///
/// It retains at most the current event and optional selected node. Each pull
/// advances at most one charged cursor unit, so caller work budgets remain
/// explicit and one opaque field can skip its descendants before traversal.
pub struct DecodeCursor {
    visit: OwnedTermVisitCursor,
    current: Option<DecodeCursorValue>,
}

/// State for incrementally discarding one unknown value subtree.
#[derive(Default)]
pub struct DecodeSkipState {
    done: bool,
}

impl DecodeCursor {
    pub(crate) fn new(source: OwnedTerm) -> Self {
        Self {
            visit: OwnedTermVisitCursor::new_for_typed_decode(source),
            current: None,
        }
    }

    /// Pull one event, retaining its exact source node when requested.
    pub fn next(&mut self, retain_current: bool) -> DecodeCursorProgress {
        self.next_with_mode(if retain_current {
            PullOneMode::Retain
        } else {
            PullOneMode::Project
        })
    }

    fn next_with_mode(&mut self, mode: PullOneMode) -> DecodeCursorProgress {
        if self.current.is_some() {
            return DecodeCursorProgress::Value { work_charged: 0 };
        }
        let mut visitor = PullOneVisitor {
            mode,
            node: None,
            event: None,
        };
        match self.visit.resume(&mut visitor, 1) {
            Err(failure) => DecodeCursorProgress::Failed {
                rejection: cursor_rejection(failure.rejection),
                work_charged: failure.work_charged,
            },
            Ok(progress) => {
                if let Some(event) = visitor.event {
                    let retained = visitor.node.map(|node| node.retain_owned_term());
                    self.current = Some(DecodeCursorValue { event, retained });
                    return DecodeCursorProgress::Value { work_charged: 1 };
                }
                match progress {
                    OwnedTermVisitCursorProgress::Pending { work_charged } => {
                        DecodeCursorProgress::Pending { work_charged }
                    }
                    OwnedTermVisitCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => DecodeCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    },
                    OwnedTermVisitCursorProgress::Ready { work_charged } => {
                        DecodeCursorProgress::Ready { work_charged }
                    }
                }
            }
        }
    }

    /// Borrow the current event without advancing the source cursor.
    pub fn current(&self) -> Option<&DecodeCursorValue> {
        self.current.as_ref()
    }

    fn current_mut(&mut self) -> Option<&mut DecodeCursorValue> {
        self.current.as_mut()
    }

    /// Consume the current event and any retained node owner.
    pub fn consume(&mut self) -> Option<DecodeCursorValue> {
        self.current.take()
    }

    /// Skip exactly one value by pruning its pending cursor subtree.
    ///
    /// If an event is already current, this removes its pending descendants
    /// without advancing the source. Otherwise the next pull uses skip mode
    /// and prunes the first term event before visiting any descendants.
    pub fn skip_value(
        &mut self,
        state: &mut DecodeSkipState,
        work_budget: usize,
    ) -> DecodeCursorProgress {
        if state.done {
            return DecodeCursorProgress::Ready { work_charged: 0 };
        }
        if work_budget == 0 {
            return DecodeCursorProgress::Pending { work_charged: 0 };
        }
        if self.current.is_some() {
            if !self.visit.discard_current_node_subtree() {
                return DecodeCursorProgress::Failed {
                    rejection: OwnedDecodeRejection::Projection,
                    work_charged: 0,
                };
            }
            self.current.take();
            state.done = true;
            return DecodeCursorProgress::Ready { work_charged: 0 };
        }

        match self.next_with_mode(PullOneMode::Skip) {
            DecodeCursorProgress::Value { work_charged } => {
                self.current.take();
                state.done = true;
                DecodeCursorProgress::Ready { work_charged }
            }
            DecodeCursorProgress::Pending { work_charged } => {
                DecodeCursorProgress::Pending { work_charged }
            }
            DecodeCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => DecodeCursorProgress::NeedCapacity {
                work_charged,
                required,
            },
            DecodeCursorProgress::Ready { work_charged } => DecodeCursorProgress::Failed {
                rejection: OwnedDecodeRejection::Projection,
                work_charged,
            },
            DecodeCursorProgress::Failed {
                rejection,
                work_charged,
            } => DecodeCursorProgress::Failed {
                rejection,
                work_charged,
            },
        }
    }

    /// Grow the existing cursor's checked traversal stack between pulls.
    ///
    /// # Errors
    ///
    /// Returns the cursor's storage refusal if it cannot reserve `required`
    /// traversal entries.
    pub fn reserve_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), OwnedTermVisitCursorCapacityRejection> {
        self.visit.reserve_work_capacity(required)
    }

    fn into_source(self) -> OwnedTerm {
        self.visit.into_source()
    }

    fn publish_magic_and_into_source(
        self,
    ) -> Result<OwnedTerm, (OwnedTerm, dreamvm_term::MagicReferenceSaveError)> {
        let (source, deferred) = self.visit.into_source_and_deferred_magic();
        for publication in deferred {
            if let Err(error) = publication.publish() {
                return Err((source, error));
            }
        }
        Ok(source)
    }
}

/// Result of scanning one key from a selected protocol map.
#[doc(hidden)]
pub enum DecodeMapFieldProgress {
    /// One atom key is ready for the derived field dispatcher.
    Key { atom: Atom, work_charged: usize },
    /// The map and its end marker are complete.
    Ready { work_charged: usize },
    /// More cursor work remains.
    Pending { work_charged: usize },
    /// The checked cursor needs a larger work stack.
    NeedCapacity {
        work_charged: usize,
        required: usize,
    },
    /// The source has a non-atom key or malformed map shape.
    Failed {
        error: ConvError,
        work_charged: usize,
    },
    /// Source projection failed before key validation.
    Rejected {
        rejection: OwnedDecodeRejection,
        work_charged: usize,
    },
}

/// Linear scanner used by derived named structs.
#[doc(hidden)]
#[derive(Default)]
pub struct DecodeMapFieldCursor {
    phase: u8,
    remaining: usize,
}

impl DecodeMapFieldCursor {
    /// Read the next atom key, skipping no value automatically.
    ///
    /// # Panics
    ///
    /// Panics if the internal map phase disagrees with the current cursor
    /// event.
    pub fn next_key(
        &mut self,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeMapFieldProgress {
        let mut charged = 0;
        while charged < work_budget {
            match self.phase {
                0 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait::<()>(progress, charged) {
                        return match progress {
                            DecodeProgress::Pending { work_charged } => {
                                DecodeMapFieldProgress::Pending { work_charged }
                            }
                            DecodeProgress::NeedCursorCapacity {
                                work_charged,
                                required,
                            } => DecodeMapFieldProgress::NeedCapacity {
                                work_charged,
                                required,
                            },
                            DecodeProgress::Rejected {
                                rejection,
                                work_charged,
                            } => DecodeMapFieldProgress::Rejected {
                                rejection,
                                work_charged,
                            },
                            _ => unreachable!("cursor wait only returns source progress"),
                        };
                    }
                    let event = cursor.current().expect("map begin event").event();
                    let DecodeEvent::BeginMap { pair_count } = event else {
                        let observed = event_name(event);
                        cursor.consume();
                        return DecodeMapFieldProgress::Failed {
                            error: ConvError::wrong_type("map", observed),
                            work_charged: charged + 1,
                        };
                    };
                    self.remaining = *pair_count;
                    self.phase = if self.remaining == 0 { 3 } else { 1 };
                    cursor.consume();
                    charged += 1;
                }
                1 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait::<()>(progress, charged) {
                        return match progress {
                            DecodeProgress::Pending { work_charged } => {
                                DecodeMapFieldProgress::Pending { work_charged }
                            }
                            DecodeProgress::NeedCursorCapacity {
                                work_charged,
                                required,
                            } => DecodeMapFieldProgress::NeedCapacity {
                                work_charged,
                                required,
                            },
                            DecodeProgress::Rejected {
                                rejection,
                                work_charged,
                            } => DecodeMapFieldProgress::Rejected {
                                rejection,
                                work_charged,
                            },
                            _ => unreachable!("cursor wait only returns source progress"),
                        };
                    }
                    let event = cursor.current().expect("map key event").event();
                    let DecodeEvent::Atom(atom) = event else {
                        let observed = event_name(event);
                        cursor.consume();
                        return DecodeMapFieldProgress::Failed {
                            error: ConvError::wrong_type("atom map key", observed),
                            work_charged: charged + 1,
                        };
                    };
                    let atom = atom.clone();
                    cursor.consume();
                    self.phase = 2;
                    return DecodeMapFieldProgress::Key {
                        atom,
                        work_charged: charged + 1,
                    };
                }
                2 => {
                    return DecodeMapFieldProgress::Pending {
                        work_charged: charged,
                    };
                }
                3 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait::<()>(progress, charged) {
                        return match progress {
                            DecodeProgress::Pending { work_charged } => {
                                DecodeMapFieldProgress::Pending { work_charged }
                            }
                            DecodeProgress::NeedCursorCapacity {
                                work_charged,
                                required,
                            } => DecodeMapFieldProgress::NeedCapacity {
                                work_charged,
                                required,
                            },
                            DecodeProgress::Rejected {
                                rejection,
                                work_charged,
                            } => DecodeMapFieldProgress::Rejected {
                                rejection,
                                work_charged,
                            },
                            _ => unreachable!("cursor wait only returns source progress"),
                        };
                    }
                    if matches!(
                        cursor.current().map(|value| value.event()),
                        Some(DecodeEvent::End)
                    ) {
                        cursor.consume();
                        self.phase = 4;
                        return DecodeMapFieldProgress::Ready {
                            work_charged: charged + 1,
                        };
                    }
                    let observed = cursor
                        .current()
                        .map_or("missing map end", |value| event_name(value.event()));
                    cursor.consume();
                    return DecodeMapFieldProgress::Failed {
                        error: ConvError::wrong_type("complete map", observed),
                        work_charged: charged + 1,
                    };
                }
                4 => {
                    return DecodeMapFieldProgress::Ready {
                        work_charged: charged,
                    };
                }
                _ => unreachable!("map scanner phase is constructed internally"),
            }
        }
        DecodeMapFieldProgress::Pending {
            work_charged: charged,
        }
    }

    /// Finish the current key's value and make the next key available.
    pub fn finish_value(&mut self) {
        debug_assert_eq!(self.phase, 2);
        self.remaining -= 1;
        self.phase = if self.remaining == 0 { 3 } else { 1 };
    }
}

fn cursor_rejection(rejection: OwnedTermVisitCursorRejection<Infallible>) -> OwnedDecodeRejection {
    match rejection {
        OwnedTermVisitCursorRejection::EmptyWorkBudget => OwnedDecodeRejection::EmptyWorkBudget,
        OwnedTermVisitCursorRejection::Visitor(error) => match error {},
        OwnedTermVisitCursorRejection::Storage => OwnedDecodeRejection::Storage,
        OwnedTermVisitCursorRejection::Projection => OwnedDecodeRejection::Projection,
        OwnedTermVisitCursorRejection::Resource => OwnedDecodeRejection::Resource,
        OwnedTermVisitCursorRejection::PrivateTerm => OwnedDecodeRejection::PrivateTerm,
        OwnedTermVisitCursorRejection::MagicReferenceSave(_) => {
            OwnedDecodeRejection::MagicReference
        }
        OwnedTermVisitCursorRejection::Terminal => OwnedDecodeRejection::Terminal,
    }
}

/// Progress from one bounded typed decode workspace.
#[must_use = "typed decode progress must be resumed or settled"]
pub enum DecodeProgress<T> {
    /// More typed work remains.
    Pending {
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// The checked source cursor needs a larger work stack.
    NeedCursorCapacity {
        /// Work charged before requesting capacity.
        work_charged: usize,
        /// Required total cursor capacity.
        required: usize,
    },
    /// Host-only typed output storage must grow before retry.
    NeedCapacity {
        /// Work charged before the request.
        work_charged: usize,
        /// Additional typed output slots required.
        additional: usize,
    },
    /// Typed decode completed.
    Ready {
        /// Decoded value.
        value: T,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Typed decode rejected the semantic shape.
    Failed {
        /// Typed error.
        error: ConvError,
        /// Work charged before rejection.
        work_charged: usize,
    },
    /// Source projection failed before typed shape validation completed.
    Rejected {
        /// Exact source projection failure.
        rejection: OwnedDecodeRejection,
        /// Work charged before rejection.
        work_charged: usize,
    },
}

/// Map an identity-qualification failure to the build rejection for `kind`.
pub(crate) fn identity_rejection(
    error: dreamvm_term::IdentityClassificationError,
    kind: RegionSetTermBuildRejection,
) -> RegionSetTermBuildRejection {
    match error {
        dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
            RegionSetTermBuildRejection::Capacity
        }
        _ => kind,
    }
}

impl<T> DecodeProgress<T> {
    /// Add work already charged by a parent decoder to every outcome.
    #[doc(hidden)]
    pub fn with_work_offset(self, offset: usize) -> Self {
        match self {
            Self::Pending { work_charged } => Self::Pending {
                work_charged: offset + work_charged,
            },
            Self::NeedCursorCapacity {
                work_charged,
                required,
            } => Self::NeedCursorCapacity {
                work_charged: offset + work_charged,
                required,
            },
            Self::NeedCapacity {
                work_charged,
                additional,
            } => Self::NeedCapacity {
                work_charged: offset + work_charged,
                additional,
            },
            Self::Ready {
                value,
                work_charged,
            } => Self::Ready {
                value,
                work_charged: offset + work_charged,
            },
            Self::Failed {
                error,
                work_charged,
            } => Self::Failed {
                error,
                work_charged: offset + work_charged,
            },
            Self::Rejected {
                rejection,
                work_charged,
            } => Self::Rejected {
                rejection,
                work_charged: offset + work_charged,
            },
        }
    }

    /// Extract a ready child value or forward its progress to a parent decoder.
    #[doc(hidden)]
    pub fn into_ready_or<U>(self, work_offset: usize) -> Result<(T, usize), DecodeProgress<U>> {
        match self {
            Self::Pending { work_charged } => Err(DecodeProgress::Pending {
                work_charged: work_offset + work_charged,
            }),
            Self::NeedCursorCapacity {
                work_charged,
                required,
            } => Err(DecodeProgress::NeedCursorCapacity {
                work_charged: work_offset + work_charged,
                required,
            }),
            Self::NeedCapacity {
                work_charged,
                additional,
            } => Err(DecodeProgress::NeedCapacity {
                work_charged: work_offset + work_charged,
                additional,
            }),
            Self::Ready {
                value,
                work_charged,
            } => Ok((value, work_offset + work_charged)),
            Self::Failed {
                error,
                work_charged,
            } => Err(DecodeProgress::Failed {
                error,
                work_charged: work_offset + work_charged,
            }),
            Self::Rejected {
                rejection,
                work_charged,
            } => Err(DecodeProgress::Rejected {
                rejection,
                work_charged: work_offset + work_charged,
            }),
        }
    }

    /// Forward every non-final outcome unchanged and settle a `Ready` value
    /// through `ready`, which also receives the work charged by this slice.
    pub fn and_then_ready<U>(
        self,
        ready: impl FnOnce(T, usize) -> DecodeProgress<U>,
    ) -> DecodeProgress<U> {
        match self {
            Self::Pending { work_charged } => DecodeProgress::Pending { work_charged },
            Self::NeedCursorCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            Self::NeedCapacity {
                work_charged,
                additional,
            } => DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            Self::Ready {
                value,
                work_charged,
            } => ready(value, work_charged),
            Self::Failed {
                error,
                work_charged,
            } => DecodeProgress::Failed {
                error,
                work_charged,
            },
            Self::Rejected {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
        }
    }
}

/// State shared by one scalar decoder.
#[doc(hidden)]
#[derive(Default)]
pub struct ScalarDecodeState {
    terminal: bool,
}

fn event_name(event: &DecodeEvent) -> &'static str {
    match event {
        DecodeEvent::Resource => "resource",
        DecodeEvent::Small(_) | DecodeEvent::BeginBigInt { .. } => "integer",
        DecodeEvent::Atom(_) => "atom",
        DecodeEvent::Nil => "nil",
        DecodeEvent::Float(_) => "float",
        DecodeEvent::BigIntLimb(_) | DecodeEvent::EndBigInt => "integer continuation",
        DecodeEvent::Reference(_) => "reference",
        DecodeEvent::Port(_) => "port",
        DecodeEvent::Pid(_) => "pid",
        DecodeEvent::BeginBinary { .. }
        | DecodeEvent::BinaryChunk { .. }
        | DecodeEvent::EndBinary => "binary",
        DecodeEvent::BeginTuple { .. } => "tuple",
        DecodeEvent::BeginCons => "cons",
        DecodeEvent::BeginMap { .. } => "map",
        DecodeEvent::BeginFun(_) => "fun",
        DecodeEvent::BeginNativeRecord { .. }
        | DecodeEvent::NativeRecordField { .. }
        | DecodeEvent::NativeRecordValue { .. } => "native record",
        DecodeEvent::End => "container end",
    }
}

fn cursor_wait<T>(progress: DecodeCursorProgress, charged: usize) -> Result<(), DecodeProgress<T>> {
    match progress {
        DecodeCursorProgress::Value { work_charged } => {
            let _ = work_charged;
            Ok(())
        }
        DecodeCursorProgress::Pending { work_charged } => Err(DecodeProgress::Pending {
            work_charged: charged + work_charged,
        }),
        DecodeCursorProgress::NeedCapacity {
            work_charged,
            required,
        } => Err(DecodeProgress::NeedCursorCapacity {
            work_charged: charged + work_charged,
            required,
        }),
        DecodeCursorProgress::Ready { work_charged } => Err(DecodeProgress::Rejected {
            rejection: OwnedDecodeRejection::Projection,
            work_charged: charged + work_charged,
        }),
        DecodeCursorProgress::Failed {
            rejection,
            work_charged,
        } => Err(DecodeProgress::Rejected {
            rejection,
            work_charged: charged + work_charged,
        }),
    }
}

macro_rules! scalar_decode {
    ($ty:ty, $expected:literal, $retain:expr, $convert:expr) => {
        impl Decode for $ty {
            type State = ScalarDecodeState;
            const RETAINS_CURRENT_NODE: bool = $retain;

            fn begin_decode() -> Self::State {
                ScalarDecodeState::default()
            }

            fn resume_decode(
                state: &mut Self::State,
                cursor: &mut DecodeCursor,
                work_budget: usize,
            ) -> DecodeProgress<Self> {
                if state.terminal || work_budget == 0 {
                    return DecodeProgress::Pending { work_charged: 0 };
                }
                let progress = cursor.next(Self::RETAINS_CURRENT_NODE);
                let work_charged = match cursor_wait(progress, 0) {
                    Ok(()) => cursor.current().map_or(0, |_| 1),
                    Err(progress) => return progress,
                };
                let event = cursor
                    .current()
                    .expect("value progress retains its event")
                    .event();
                state.terminal = true;
                let result = ($convert)(event);
                let observed = event_name(event);
                cursor.consume();
                match result {
                    Some(value) => DecodeProgress::Ready {
                        value,
                        work_charged,
                    },
                    None => DecodeProgress::Failed {
                        error: ConvError::wrong_type($expected, observed),
                        work_charged,
                    },
                }
            }
        }
    };
}

scalar_decode!(Atom, "atom", false, |event: &DecodeEvent| match event {
    DecodeEvent::Atom(atom) => Some(atom.clone()),
    _ => None,
});
scalar_decode!(Pid, "pid", false, |event: &DecodeEvent| match event {
    DecodeEvent::Pid(value) => Some(value.clone()),
    _ => None,
});
scalar_decode!(Port, "port", false, |event: &DecodeEvent| match event {
    DecodeEvent::Port(value) => Some(value.clone()),
    _ => None,
});
scalar_decode!(Ref, "reference", false, |event: &DecodeEvent| match event {
    DecodeEvent::Reference(value) => Some(value.clone()),
    _ => None,
});
scalar_decode!(f64, "float", false, |event: &DecodeEvent| match event {
    DecodeEvent::Float(value) => Some(*value),
    _ => None,
});
scalar_decode!(f32, "float", false, |event: &DecodeEvent| match event {
    DecodeEvent::Float(value) => Some(*value as f32),
    _ => None,
});

impl Decode for bool {
    type State = ScalarDecodeState;

    fn begin_decode() -> Self::State {
        ScalarDecodeState::default()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if state.terminal || work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let progress = cursor.next(false);
        let work_charged = match cursor_wait(progress, 0) {
            Ok(()) => cursor.current().map_or(0, |_| 1),
            Err(progress) => return progress,
        };
        let event = cursor
            .current()
            .expect("value progress retains its event")
            .event();
        let value = match event {
            DecodeEvent::Atom(atom) if atom.as_str() == "true" => Some(true),
            DecodeEvent::Atom(atom) if atom.as_str() == "false" => Some(false),
            _ => None,
        };
        let observed = event_name(event);
        state.terminal = true;
        cursor.consume();
        match value {
            Some(value) => DecodeProgress::Ready {
                value,
                work_charged,
            },
            None => DecodeProgress::Failed {
                error: ConvError::wrong_type("boolean atom true or false", observed),
                work_charged,
            },
        }
    }
}

#[doc(hidden)]
#[derive(Default)]
pub struct IntegerDecodeState {
    phase: u8,
    sign: Option<dreamvm_term::FragmentBigIntSign>,
    limb: u64,
}

fn decode_integer<T: TryFrom<i128>>(
    state: &mut IntegerDecodeState,
    cursor: &mut DecodeCursor,
    work_budget: usize,
    expected: &'static str,
) -> DecodeProgress<T> {
    if state.phase == 4 || work_budget == 0 {
        return DecodeProgress::Pending { work_charged: 0 };
    }
    let mut charged = 0;
    while charged < work_budget {
        let progress = cursor.next(false);
        if let Err(progress) = cursor_wait(progress, charged) {
            return progress;
        }
        let event = cursor.current().expect("integer event").event();
        match (state.phase, event) {
            (0, DecodeEvent::Small(value)) => {
                let value = i128::from(*value);
                cursor.consume();
                state.phase = 4;
                return match T::try_from(value) {
                    Ok(value) => DecodeProgress::Ready {
                        value,
                        work_charged: charged + 1,
                    },
                    Err(_) => DecodeProgress::Failed {
                        error: ConvError::wrong_type(expected, "integer outside target range"),
                        work_charged: charged + 1,
                    },
                };
            }
            (
                0,
                DecodeEvent::BeginBigInt {
                    sign,
                    limb_count: 1,
                },
            ) => {
                state.sign = Some(*sign);
                state.phase = 1;
                cursor.consume();
                charged += 1;
            }
            (0, DecodeEvent::BeginBigInt { .. }) => {
                cursor.consume();
                state.phase = 4;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, "integer outside target range"),
                    work_charged: charged + 1,
                };
            }
            (0, other) => {
                let observed = event_name(other);
                cursor.consume();
                state.phase = 4;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, observed),
                    work_charged: charged + 1,
                };
            }
            (1, DecodeEvent::BigIntLimb(limb)) => {
                state.limb = *limb;
                state.phase = 2;
                cursor.consume();
                charged += 1;
            }
            (1, other) => {
                let observed = event_name(other);
                cursor.consume();
                state.phase = 4;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, observed),
                    work_charged: charged + 1,
                };
            }
            (2, DecodeEvent::EndBigInt) => {
                cursor.consume();
                state.phase = 4;
                let magnitude = i128::from(state.limb);
                let value =
                    if matches!(state.sign, Some(dreamvm_term::FragmentBigIntSign::Negative)) {
                        -magnitude
                    } else {
                        magnitude
                    };
                return match T::try_from(value) {
                    Ok(value) => DecodeProgress::Ready {
                        value,
                        work_charged: charged + 1,
                    },
                    Err(_) => DecodeProgress::Failed {
                        error: ConvError::wrong_type(expected, "integer outside target range"),
                        work_charged: charged + 1,
                    },
                };
            }
            (2, other) => {
                let observed = event_name(other);
                cursor.consume();
                state.phase = 4;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, observed),
                    work_charged: charged + 1,
                };
            }
            _ => {
                return DecodeProgress::Pending {
                    work_charged: charged,
                };
            }
        }
    }
    DecodeProgress::Pending {
        work_charged: charged,
    }
}

macro_rules! signed_decode {
    ($($ty:ty),* $(,)?) => {$ (
        impl Decode for $ty {
            type State = IntegerDecodeState;
            fn begin_decode() -> Self::State { IntegerDecodeState::default() }
            fn resume_decode(
                state: &mut Self::State,
                cursor: &mut DecodeCursor,
                work_budget: usize,
            ) -> DecodeProgress<Self> {
                decode_integer(state, cursor, work_budget, stringify!($ty))
            }
        }
    )*};
}

signed_decode!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

#[doc(hidden)]
#[derive(Default)]
pub struct UnitDecodeState(u8);

impl Decode for () {
    type State = UnitDecodeState;

    fn begin_decode() -> Self::State {
        UnitDecodeState::default()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut charged = 0;
        while charged < work_budget {
            let progress = cursor.next(false);
            if let Err(progress) = cursor_wait(progress, charged) {
                return progress;
            }
            let event = cursor.current().expect("value event").event();
            match (state.0, event) {
                (0, DecodeEvent::BeginTuple { arity: 0 }) => {
                    cursor.consume();
                    state.0 = 1;
                    charged += 1;
                }
                (1, DecodeEvent::End) => {
                    cursor.consume();
                    state.0 = 2;
                    return DecodeProgress::Ready {
                        value: (),
                        work_charged: charged + 1,
                    };
                }
                _ => {
                    let observed = event_name(event);
                    cursor.consume();
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type("empty tuple", observed),
                        work_charged: charged + 1,
                    };
                }
            }
        }
        DecodeProgress::Pending {
            work_charged: charged,
        }
    }
}

#[derive(Default)]
enum BytesDecodePhase {
    #[default]
    Start,
    Chunks,
    Retained(RetainedBinaryRange),
    Terminal,
}

#[doc(hidden)]
#[derive(Default)]
pub struct BytesDecodeState {
    phase: BytesDecodePhase,
    bytes: Vec<u8>,
}

impl Decode for Bytes {
    type State = BytesDecodeState;

    fn begin_decode() -> Self::State {
        BytesDecodeState::default()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut charged = 0;
        while charged < work_budget {
            if let BytesDecodePhase::Retained(range) = &state.phase {
                const COPY_BYTES_PER_WORK: usize = 2048;
                let start = state.bytes.len();
                let end = start
                    .saturating_add((work_budget - charged).saturating_mul(COPY_BYTES_PER_WORK))
                    .min(range.bytes().len());
                state.bytes.extend_from_slice(&range.bytes()[start..end]);
                charged += (end - start).div_ceil(COPY_BYTES_PER_WORK);
                if end == range.bytes().len() {
                    state.phase = BytesDecodePhase::Terminal;
                    return DecodeProgress::Ready {
                        value: Bytes(std::mem::take(&mut state.bytes)),
                        work_charged: charged,
                    };
                }
                return DecodeProgress::Pending {
                    work_charged: charged,
                };
            }
            let progress = cursor.next(false);
            if let Err(progress) = cursor_wait(progress, charged) {
                return progress;
            }
            let event = cursor.current().expect("binary event").event();
            match (&state.phase, event) {
                (BytesDecodePhase::Start, DecodeEvent::BeginBinary { bit_len, .. }) => {
                    if !bit_len.is_multiple_of(8) {
                        cursor.consume();
                        return DecodeProgress::Failed {
                            error: ConvError::wrong_type("whole-byte binary", "bitstring"),
                            work_charged: charged + 1,
                        };
                    }
                    let Some(size) = usize::try_from(bit_len / 8).ok() else {
                        return DecodeProgress::NeedCapacity {
                            work_charged: charged,
                            additional: usize::MAX,
                        };
                    };
                    if state.bytes.try_reserve_exact(size).is_err() {
                        return DecodeProgress::NeedCapacity {
                            work_charged: charged,
                            additional: size,
                        };
                    }
                    state.phase = match cursor.visit.retain_current_byte_aligned_binary() {
                        Ok(Some(range)) => BytesDecodePhase::Retained(range),
                        Ok(None) => BytesDecodePhase::Chunks,
                        Err(rejection) => {
                            return DecodeProgress::Rejected {
                                rejection: match rejection {
                                    RegionSetTermBuildRejection::Allocation
                                    | RegionSetTermBuildRejection::Capacity => {
                                        OwnedDecodeRejection::Storage
                                    }
                                    _ => OwnedDecodeRejection::Projection,
                                },
                                work_charged: charged,
                            };
                        }
                    };
                    cursor.consume();
                    charged += 1;
                }
                (BytesDecodePhase::Chunks, DecodeEvent::BinaryChunk { bits, width }) => {
                    if !width.is_multiple_of(8) {
                        cursor.consume();
                        return DecodeProgress::Failed {
                            error: ConvError::wrong_type("whole-byte binary", "bitstring"),
                            work_charged: charged + 1,
                        };
                    }
                    let byte_count = usize::from(*width / 8);
                    let bytes = bits.to_be_bytes();
                    state.bytes.extend_from_slice(&bytes[..byte_count]);
                    cursor.consume();
                    charged += 1;
                }
                (BytesDecodePhase::Chunks, DecodeEvent::EndBinary) => {
                    cursor.consume();
                    state.phase = BytesDecodePhase::Terminal;
                    return DecodeProgress::Ready {
                        value: Bytes(std::mem::take(&mut state.bytes)),
                        work_charged: charged + 1,
                    };
                }
                _ => {
                    let observed = event_name(event);
                    cursor.consume();
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type("binary", observed),
                        work_charged: charged + 1,
                    };
                }
            }
        }
        DecodeProgress::Pending {
            work_charged: charged,
        }
    }
}

#[doc(hidden)]
pub struct StringDecodeState(BytesDecodeState);

impl Decode for String {
    type State = StringDecodeState;

    fn begin_decode() -> Self::State {
        StringDecodeState(BytesDecodeState::default())
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        match Bytes::resume_decode(&mut state.0, cursor, work_budget) {
            DecodeProgress::Pending { work_charged } => DecodeProgress::Pending { work_charged },
            DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            DecodeProgress::Ready {
                value,
                work_charged,
            } => match String::from_utf8(value.into_vec()) {
                Ok(value) => DecodeProgress::Ready {
                    value,
                    work_charged,
                },
                Err(_) => DecodeProgress::Failed {
                    error: ConvError::wrong_type("UTF-8 binary", "non-UTF-8 binary"),
                    work_charged,
                },
            },
            DecodeProgress::Failed {
                error,
                work_charged,
            } => DecodeProgress::Failed {
                error,
                work_charged,
            },
            DecodeProgress::Rejected {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
        }
    }
}

#[doc(hidden)]
pub struct OwnedTermDecodeState;

impl Decode for OwnedTerm {
    type State = OwnedTermDecodeState;
    const RETAINS_CURRENT_NODE: bool = true;

    fn begin_decode() -> Self::State {
        OwnedTermDecodeState
    }

    fn resume_decode(
        _state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let progress = cursor.next(true);
        let work_charged = match cursor_wait(progress, 0) {
            Ok(()) => cursor.current().map_or(0, |_| 1),
            Err(progress) => return progress,
        };
        let value = cursor
            .current_mut()
            .and_then(DecodeCursorValue::take_retained);
        cursor.consume();
        match value {
            Some(value) => DecodeProgress::Ready {
                value,
                work_charged,
            },
            None => DecodeProgress::Rejected {
                rejection: OwnedDecodeRejection::Projection,
                work_charged,
            },
        }
    }
}

#[doc(hidden)]
pub struct ResourceDecodeState<T>(std::marker::PhantomData<T>);

impl<T: dreamvm_resources::ResourceState> Decode for dreamvm_resources::Resource<T> {
    type State = ResourceDecodeState<T>;
    const RETAINS_CURRENT_NODE: bool = true;

    fn begin_decode() -> Self::State {
        ResourceDecodeState(std::marker::PhantomData)
    }

    fn resume_decode(
        _state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let progress = cursor.next(true);
        let work_charged = match cursor_wait(progress, 0) {
            Ok(()) => cursor.current().map_or(0, |_| 1),
            Err(progress) => return progress,
        };
        let retained = cursor
            .current_mut()
            .and_then(DecodeCursorValue::take_retained);
        cursor.consume();
        match retained {
            Some(source) => match source.as_resource_ref() {
                Ok(Some(resource)) => match Self::from_resource_ref(&resource) {
                    Ok(value) => DecodeProgress::Ready {
                        value,
                        work_charged,
                    },
                    Err(_) => DecodeProgress::Failed {
                        error: ConvError::wrong_type(std::any::type_name::<T>(), "resource"),
                        work_charged,
                    },
                },
                Ok(None) => DecodeProgress::Failed {
                    error: ConvError::wrong_type(std::any::type_name::<T>(), "other"),
                    work_charged,
                },
                Err(_) => DecodeProgress::Rejected {
                    rejection: OwnedDecodeRejection::Projection,
                    work_charged,
                },
            },
            None => DecodeProgress::Rejected {
                rejection: OwnedDecodeRejection::Projection,
                work_charged,
            },
        }
    }
}

#[doc(hidden)]
pub enum OptionDecodeState<T: Decode> {
    Start,
    Some(T::State),
    Terminal,
}

impl<T: Decode> Decode for Option<T> {
    type State = OptionDecodeState<T>;
    const RETAINS_CURRENT_NODE: bool = T::RETAINS_CURRENT_NODE;

    fn begin_decode() -> Self::State {
        OptionDecodeState::Start
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let mut charged = 0;
        if matches!(state, OptionDecodeState::Start) {
            let progress = cursor.next(T::RETAINS_CURRENT_NODE);
            charged = match cursor_wait(progress, 0) {
                Ok(()) => cursor.current().map_or(0, |_| 1),
                Err(progress) => return progress,
            };
            if matches!(
                cursor.current().map(|value| value.event()),
                Some(DecodeEvent::Atom(atom)) if atom.as_str() == "nil"
            ) {
                cursor.consume();
                *state = OptionDecodeState::Terminal;
                return DecodeProgress::Ready {
                    value: None,
                    work_charged: charged,
                };
            }
            *state = OptionDecodeState::Some(T::begin_decode());
        }
        let OptionDecodeState::Some(child) = state else {
            return DecodeProgress::Pending { work_charged: 0 };
        };
        let remaining = work_budget.saturating_sub(charged);
        if remaining == 0 {
            return DecodeProgress::Pending {
                work_charged: charged,
            };
        }
        match T::resume_decode(child, cursor, remaining) {
            DecodeProgress::Ready {
                value,
                work_charged,
            } => {
                *state = OptionDecodeState::Terminal;
                DecodeProgress::Ready {
                    value: Some(value),
                    work_charged: charged + work_charged,
                }
            }
            DecodeProgress::Pending { work_charged } => DecodeProgress::Pending {
                work_charged: charged + work_charged,
            },
            DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged: charged + work_charged,
                required,
            },
            DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => DecodeProgress::NeedCapacity {
                work_charged: charged + work_charged,
                additional,
            },
            DecodeProgress::Failed {
                error,
                work_charged,
            } => DecodeProgress::Failed {
                error,
                work_charged: charged + work_charged,
            },
            DecodeProgress::Rejected {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged: charged + work_charged,
            },
        }
    }
}

#[doc(hidden)]
pub struct VecDecodeState<T: Decode> {
    phase: u8,
    close_depth: usize,
    head: Option<T::State>,
    values: Vec<T>,
}

impl<T: Decode> Decode for Vec<T> {
    type State = VecDecodeState<T>;

    fn begin_decode() -> Self::State {
        VecDecodeState {
            phase: 0,
            close_depth: 0,
            head: None,
            values: Vec::new(),
        }
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut charged = 0;
        while charged < work_budget {
            match state.phase {
                0 | 2 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait(progress, charged) {
                        return progress;
                    }
                    let event = cursor.current().expect("list event").event();
                    match event {
                        DecodeEvent::BeginCons => {
                            if state.values.try_reserve(1).is_err() {
                                return DecodeProgress::NeedCapacity {
                                    work_charged: charged,
                                    additional: 1,
                                };
                            }
                            cursor.consume();
                            state.close_depth = match state.close_depth.checked_add(1) {
                                Some(depth) => depth,
                                None => {
                                    return DecodeProgress::Failed {
                                        error: ConvError::wrong_type("proper list", "too deep"),
                                        work_charged: charged + 1,
                                    };
                                }
                            };
                            state.head = Some(T::begin_decode());
                            state.phase = 1;
                            charged += 1;
                        }
                        DecodeEvent::Nil if state.close_depth == 0 => {
                            cursor.consume();
                            return DecodeProgress::Ready {
                                value: std::mem::take(&mut state.values),
                                work_charged: charged + 1,
                            };
                        }
                        DecodeEvent::Nil => {
                            cursor.consume();
                            state.phase = 3;
                            charged += 1;
                        }
                        _ => {
                            let observed = event_name(event);
                            cursor.consume();
                            return DecodeProgress::Failed {
                                error: ConvError::wrong_type("proper list", observed),
                                work_charged: charged + 1,
                            };
                        }
                    }
                }
                1 => match T::resume_decode(
                    state.head.as_mut().expect("list element state"),
                    cursor,
                    work_budget - charged,
                ) {
                    DecodeProgress::Ready {
                        value,
                        work_charged,
                    } => {
                        charged += work_charged;
                        state.values.push(value);
                        state.head = None;
                        state.phase = 2;
                    }
                    DecodeProgress::Pending { work_charged } => {
                        return DecodeProgress::Pending {
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeProgress::NeedCursorCapacity {
                        work_charged,
                        required,
                    } => {
                        return DecodeProgress::NeedCursorCapacity {
                            work_charged: charged + work_charged,
                            required,
                        };
                    }
                    DecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => {
                        return DecodeProgress::NeedCapacity {
                            work_charged: charged + work_charged,
                            additional,
                        };
                    }
                    DecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        return DecodeProgress::Failed {
                            error,
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeProgress::Rejected {
                        rejection,
                        work_charged,
                    } => {
                        return DecodeProgress::Rejected {
                            rejection,
                            work_charged: charged + work_charged,
                        };
                    }
                },
                3 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait(progress, charged) {
                        return progress;
                    }
                    match cursor.current().expect("list end").event() {
                        DecodeEvent::End => {
                            cursor.consume();
                            state.close_depth -= 1;
                            state.phase = if state.close_depth == 0 { 4 } else { 3 };
                            charged += 1;
                        }
                        event => {
                            let observed = event_name(event);
                            cursor.consume();
                            return DecodeProgress::Failed {
                                error: ConvError::wrong_type("proper list end", observed),
                                work_charged: charged + 1,
                            };
                        }
                    }
                }
                4 => {
                    return DecodeProgress::Ready {
                        value: std::mem::take(&mut state.values),
                        work_charged: charged,
                    };
                }
                _ => unreachable!("list decoder phase is constructed internally"),
            }
        }
        DecodeProgress::Pending {
            work_charged: charged,
        }
    }
}

#[doc(hidden)]
pub struct HashMapDecodeState<K: Decode, V: Decode, S> {
    phase: u8,
    remaining: usize,
    key_state: Option<K::State>,
    value_state: Option<V::State>,
    key: Option<K>,
    values: std::collections::HashMap<K, V, S>,
}

impl<K, V, S> Decode for std::collections::HashMap<K, V, S>
where
    K: Decode + Eq + std::hash::Hash,
    V: Decode,
    S: std::hash::BuildHasher + Default,
{
    type State = HashMapDecodeState<K, V, S>;

    fn begin_decode() -> Self::State {
        HashMapDecodeState {
            phase: 0,
            remaining: 0,
            key_state: None,
            value_state: None,
            key: None,
            values: std::collections::HashMap::with_hasher(S::default()),
        }
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut charged = 0;
        while charged < work_budget {
            match state.phase {
                0 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait(progress, charged) {
                        return progress;
                    }
                    let event = cursor.current().expect("map event").event();
                    let DecodeEvent::BeginMap { pair_count } = event else {
                        let observed = event_name(event);
                        cursor.consume();
                        return DecodeProgress::Failed {
                            error: ConvError::wrong_type("map", observed),
                            work_charged: charged + 1,
                        };
                    };
                    if state.values.try_reserve(*pair_count).is_err() {
                        return DecodeProgress::NeedCapacity {
                            work_charged: charged,
                            additional: *pair_count,
                        };
                    }
                    state.remaining = *pair_count;
                    state.phase = if *pair_count == 0 { 3 } else { 1 };
                    cursor.consume();
                    charged += 1;
                }
                1 => {
                    if state.key_state.is_none() {
                        state.key_state = Some(K::begin_decode());
                    }
                    match K::resume_decode(
                        state.key_state.as_mut().expect("map key state"),
                        cursor,
                        work_budget - charged,
                    ) {
                        DecodeProgress::Ready {
                            value,
                            work_charged,
                        } => {
                            charged += work_charged;
                            state.key = Some(value);
                            state.key_state = None;
                            state.phase = 2;
                        }
                        DecodeProgress::Pending { work_charged } => {
                            return DecodeProgress::Pending {
                                work_charged: charged + work_charged,
                            };
                        }
                        DecodeProgress::NeedCursorCapacity {
                            work_charged,
                            required,
                        } => {
                            return DecodeProgress::NeedCursorCapacity {
                                work_charged: charged + work_charged,
                                required,
                            };
                        }
                        DecodeProgress::NeedCapacity {
                            work_charged,
                            additional,
                        } => {
                            return DecodeProgress::NeedCapacity {
                                work_charged: charged + work_charged,
                                additional,
                            };
                        }
                        DecodeProgress::Failed {
                            error,
                            work_charged,
                        } => {
                            return DecodeProgress::Failed {
                                error,
                                work_charged: charged + work_charged,
                            };
                        }
                        DecodeProgress::Rejected {
                            rejection,
                            work_charged,
                        } => {
                            return DecodeProgress::Rejected {
                                rejection,
                                work_charged: charged + work_charged,
                            };
                        }
                    }
                }
                2 => {
                    if state.value_state.is_none() {
                        state.value_state = Some(V::begin_decode());
                    }
                    match V::resume_decode(
                        state.value_state.as_mut().expect("map value state"),
                        cursor,
                        work_budget - charged,
                    ) {
                        DecodeProgress::Ready {
                            value,
                            work_charged,
                        } => {
                            charged += work_charged;
                            state
                                .values
                                .insert(state.key.take().expect("decoded map key"), value);
                            state.value_state = None;
                            state.remaining -= 1;
                            state.phase = if state.remaining == 0 { 3 } else { 1 };
                        }
                        DecodeProgress::Pending { work_charged } => {
                            return DecodeProgress::Pending {
                                work_charged: charged + work_charged,
                            };
                        }
                        DecodeProgress::NeedCursorCapacity {
                            work_charged,
                            required,
                        } => {
                            return DecodeProgress::NeedCursorCapacity {
                                work_charged: charged + work_charged,
                                required,
                            };
                        }
                        DecodeProgress::NeedCapacity {
                            work_charged,
                            additional,
                        } => {
                            return DecodeProgress::NeedCapacity {
                                work_charged: charged + work_charged,
                                additional,
                            };
                        }
                        DecodeProgress::Failed {
                            error,
                            work_charged,
                        } => {
                            return DecodeProgress::Failed {
                                error,
                                work_charged: charged + work_charged,
                            };
                        }
                        DecodeProgress::Rejected {
                            rejection,
                            work_charged,
                        } => {
                            return DecodeProgress::Rejected {
                                rejection,
                                work_charged: charged + work_charged,
                            };
                        }
                    }
                }
                3 => {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait(progress, charged) {
                        return progress;
                    }
                    if matches!(
                        cursor.current().map(|value| value.event()),
                        Some(DecodeEvent::End)
                    ) {
                        cursor.consume();
                        return DecodeProgress::Ready {
                            value: std::mem::take(&mut state.values),
                            work_charged: charged + 1,
                        };
                    }
                    let observed = cursor
                        .current()
                        .map_or("missing map end", |value| event_name(value.event()));
                    cursor.consume();
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type("complete map", observed),
                        work_charged: charged + 1,
                    };
                }
                _ => unreachable!("map decoder phase is constructed internally"),
            }
        }
        DecodeProgress::Pending {
            work_charged: charged,
        }
    }
}

/// Continuation for tuple children after a tagged tuple's tag has been read.
#[doc(hidden)]
pub trait DecodeTupleFields: Sized {
    /// Move-only state for the tuple's child decoders.
    type State;

    /// Begin decoding after the enclosing tuple header has already been read.
    fn begin_tuple_fields() -> Self::State;

    /// Decode the child values and consume the enclosing tuple's end marker.
    fn resume_tuple_fields(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self>;
}

#[doc(hidden)]
#[derive(Default)]
pub struct EmptyTupleFieldsState(bool);

impl DecodeTupleFields for () {
    type State = EmptyTupleFieldsState;

    fn begin_tuple_fields() -> Self::State {
        EmptyTupleFieldsState::default()
    }

    fn resume_tuple_fields(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if state.0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let progress = cursor.next(false);
        if let Err(progress) = cursor_wait(progress, 0) {
            return progress;
        }
        if matches!(
            cursor.current().map(|value| value.event()),
            Some(DecodeEvent::End)
        ) {
            cursor.consume();
            state.0 = true;
            DecodeProgress::Ready {
                value: (),
                work_charged: 1,
            }
        } else {
            let observed = cursor
                .current()
                .map_or("missing tuple end", |value| event_name(value.event()));
            cursor.consume();
            DecodeProgress::Failed {
                error: ConvError::wrong_type("complete tuple", observed),
                work_charged: 1,
            }
        }
    }
}

macro_rules! impl_tuple_decode {
    ($state:ident; $(($ty:ident, $index:tt)),+ $(,)?) => {
        #[doc(hidden)]
        pub struct $state<$($ty: Decode),+> { phase: usize, states: ($(Option<$ty::State>,)+), values: ($(Option<$ty>,)+) }

        impl<$($ty: Decode),+> DecodeTupleFields for ($($ty,)+) {
            type State = $state<$($ty),+>;
            fn begin_tuple_fields() -> Self::State {
                $state { phase: 1, states: ($(None::<$ty::State>,)+), values: ($(None::<$ty>,)+) }
            }
            fn resume_tuple_fields(state: &mut Self::State, cursor: &mut DecodeCursor, work_budget: usize) -> DecodeProgress<Self> {
                let mut charged = 0;
                while charged < work_budget {
                    $(if charged < work_budget && state.phase == $index + 1 {
                        if state.states.$index.is_none() { state.states.$index = Some($ty::begin_decode()); }
                        match $ty::resume_decode(
                            state.states.$index.as_mut().expect("tuple child state"),
                            cursor,
                            work_budget - charged,
                        )
                        .into_ready_or::<Self>(charged)
                        {
                            Ok((value, work_charged)) => {
                                charged = work_charged;
                                state.values.$index = Some(value);
                                state.states.$index = None;
                                state.phase += 1;
                            }
                            Err(progress) => return progress,
                        }
                    })+
                    if charged < work_budget && state.phase == impl_tuple_decode!(@count $($ty),+) + 1 {
                        let progress = cursor.next(false);
                        if let Err(progress) = cursor_wait(progress, charged) { return progress; }
                        if matches!(cursor.current().map(|value| value.event()), Some(DecodeEvent::End)) {
                            cursor.consume();
                            state.phase += 1;
                            return DecodeProgress::Ready { value: ($(state.values.$index.take().expect("decoded tuple field"),)+), work_charged: charged + 1 };
                        }
                        let observed = cursor.current().map_or("missing tuple end", |value| event_name(value.event())); cursor.consume();
                        return DecodeProgress::Failed { error: ConvError::wrong_type("complete tuple", observed), work_charged: charged + 1 };
                    }
                }
                DecodeProgress::Pending { work_charged: charged }
            }
        }

        impl<$($ty: Decode),+> Decode for ($($ty,)+) {
            type State = $state<$($ty),+>;
            fn begin_decode() -> Self::State {
                let mut state = <Self as DecodeTupleFields>::begin_tuple_fields();
                state.phase = 0;
                state
            }
            fn resume_decode(state: &mut Self::State, cursor: &mut DecodeCursor, work_budget: usize) -> DecodeProgress<Self> {
                if work_budget == 0 { return DecodeProgress::Pending { work_charged: 0 }; }
                let mut charged = 0;
                if state.phase == 0 {
                    let progress = cursor.next(false);
                    if let Err(progress) = cursor_wait(progress, 0) { return progress; }
                    let event = cursor.current().expect("tuple event").event();
                    let arity = impl_tuple_decode!(@count $($ty),+);
                    if !matches!(event, DecodeEvent::BeginTuple { arity: observed } if *observed == arity) {
                        let observed = event_name(event); cursor.consume();
                        return DecodeProgress::Failed { error: ConvError::wrong_type("tuple with matching arity", observed), work_charged: 1 };
                    }
                    cursor.consume(); state.phase = 1; charged = 1;
                }
                <Self as DecodeTupleFields>::resume_tuple_fields(state, cursor, work_budget - charged).with_work_offset(charged)
            }
        }
    };
    (@count $head:ident $(,$tail:ident)*) => { 1usize $(+ { let _ = stringify!($tail); 1usize })* };
}

impl_tuple_decode!(TupleDecodeState1; (A, 0));
impl_tuple_decode!(TupleDecodeState2; (A, 0), (B, 1));
impl_tuple_decode!(TupleDecodeState3; (A, 0), (B, 1), (C, 2));
impl_tuple_decode!(TupleDecodeState4; (A, 0), (B, 1), (C, 2), (D, 3));
impl_tuple_decode!(TupleDecodeState5; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
impl_tuple_decode!(TupleDecodeState6; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
impl_tuple_decode!(TupleDecodeState7; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));

/// Resumable state for decoding a BEAM list into a Rust vector.
pub type ListDecodeState<T> = VecDecodeState<T>;
/// Resumable state for decoding a BEAM map into a Rust hash map.
pub type MapEntryDecodeState<K, V, S> = HashMapDecodeState<K, V, S>;

/// Why one bounded owned decode could not finish.
#[derive(Debug)]
pub enum OwnedDecodeRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The optional source-free document consumer rejected the event stream.
    Document(dreamvm_bif_traits::TermDocumentRejection),
    /// Host-only traversal or semantic output storage was unavailable.
    Storage,
    /// The immutable source failed its sealed projection contract.
    Projection,
    /// A resource could not be projected from the retained source.
    Resource,
    /// An internal-only term family reached the public native boundary.
    PrivateTerm,
    /// A magic reference could not preserve its recovery association.
    MagicReference,
    /// A completed or rejected session was resumed.
    Terminal,
    /// The typed decoder rejected the semantic document.
    Typed(ConvError),
}

impl From<dreamvm_bif_traits::TermDocumentSessionRejection> for OwnedDecodeRejection {
    fn from(rejection: dreamvm_bif_traits::TermDocumentSessionRejection) -> Self {
        use dreamvm_bif_traits::TermDocumentSessionRejection as Lower;
        match rejection {
            Lower::EmptyWorkBudget => Self::EmptyWorkBudget,
            Lower::Document(rejection) => Self::Document(rejection),
            Lower::Storage => Self::Storage,
            Lower::Projection => Self::Projection,
            Lower::Resource => Self::Resource,
            Lower::PrivateTerm => Self::PrivateTerm,
            Lower::MagicReference => Self::MagicReference,
            Lower::Terminal => Self::Terminal,
        }
    }
}

/// Capacity requested by one resumable decode session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedDecodeCapacityRequest {
    /// The source cursor needs this total opaque traversal-stack capacity.
    CursorWork(usize),
    /// Destination semantic storage could not reserve for this work slice.
    DocumentWork(usize),
    /// Typed output storage requires this many additional slots.
    TypedOutput(usize),
}

/// Capacity requested by the canonical bounded document session.
#[doc(hidden)]
pub use dreamvm_bif_traits::TermDocumentCapacityRequest as OwnedTermDocumentCapacityRequest;
/// Progress from the canonical bounded document session.
#[doc(hidden)]
pub use dreamvm_bif_traits::TermDocumentProgress as OwnedTermDocumentProgress;
/// Canonical bounded document session shared with selected runtime settlement.
#[doc(hidden)]
pub use dreamvm_bif_traits::TermDocumentSession as OwnedTermDocumentSession;

struct OwnedDecodePhase<T: Decode> {
    cursor: DecodeCursor,
    state: T::State,
}

/// Move-only bounded semantic decode session retaining one exact source.
#[must_use = "a decode session must resume, finish, or recover its source"]
pub struct OwnedDecodeSession<T: Decode> {
    phase: OwnedDecodePhase<T>,
}

impl<T: Decode> OwnedDecodeSession<T> {
    /// Retain `source` without reading it or allocating traversal storage.
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            phase: OwnedDecodePhase {
                cursor: DecodeCursor::new(source),
                state: T::begin_decode(),
            },
        }
    }

    /// Run `source` to completion in slices of `work_budget`, growing the
    /// source cursor on request.
    ///
    /// # Errors
    ///
    /// Returns the exact source with the decode rejection. A request to grow
    /// typed output storage, or a refused cursor growth, is reported as
    /// [`OwnedDecodeRejection::Storage`].
    pub fn drive(
        source: OwnedTerm,
        work_budget: usize,
    ) -> Result<(OwnedTerm, T), (OwnedTerm, OwnedDecodeRejection)> {
        let mut session = Self::new(source);
        loop {
            match session.resume(work_budget) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => match pending.reserve_cursor_capacity(required) {
                    Ok(reserved) => session = reserved,
                    Err(failure) => {
                        return Err((failure.session.into_source(), OwnedDecodeRejection::Storage));
                    }
                },
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => return Err((pending.into_source(), OwnedDecodeRejection::Storage)),
                OwnedDecodeProgress::Ready { source, value, .. } => return Ok((source, value)),
                OwnedDecodeProgress::Failed {
                    source, rejection, ..
                } => return Err((source, rejection)),
            }
        }
    }

    /// Recover the exact source retained by this session.
    pub fn into_source(self) -> OwnedTerm {
        self.phase.cursor.into_source()
    }

    /// Grow the opaque source cursor between source-read continuations.
    ///
    /// # Errors
    ///
    /// Returns the unchanged session if cursor storage cannot be reserved or
    /// source visitation has already finished.
    #[allow(
        clippy::result_large_err,
        reason = "capacity refusal returns the exact move-only decode session without allocating"
    )]
    pub fn reserve_cursor_capacity(
        self,
        required: usize,
    ) -> Result<Self, OwnedDecodeCapacityFailure<T>> {
        let Self { phase } = self;
        let OwnedDecodePhase { mut cursor, state } = phase;
        match cursor.reserve_capacity(required) {
            Ok(()) => Ok(Self {
                phase: OwnedDecodePhase { cursor, state },
            }),
            Err(rejection) => Err(OwnedDecodeCapacityFailure {
                session: Self {
                    phase: OwnedDecodePhase { cursor, state },
                },
                rejection,
            }),
        }
    }

    /// Advance source projection or typed decoding under a positive budget.
    pub fn resume(self, work_budget: usize) -> OwnedDecodeProgress<T> {
        if work_budget == 0 {
            return OwnedDecodeProgress::Failed {
                source: self.into_source(),
                rejection: OwnedDecodeRejection::EmptyWorkBudget,
                work_charged: 0,
            };
        }
        let Self { phase } = self;
        let OwnedDecodePhase {
            mut cursor,
            mut state,
        } = phase;
        match T::resume_decode(&mut state, &mut cursor, work_budget) {
            DecodeProgress::Pending { work_charged } => OwnedDecodeProgress::Pending {
                session: Self {
                    phase: OwnedDecodePhase { cursor, state },
                },
                work_charged,
            },
            DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            } => OwnedDecodeProgress::NeedCapacity {
                session: Self {
                    phase: OwnedDecodePhase { cursor, state },
                },
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            },
            DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => OwnedDecodeProgress::NeedCapacity {
                session: Self {
                    phase: OwnedDecodePhase { cursor, state },
                },
                request: OwnedDecodeCapacityRequest::TypedOutput(additional),
                work_charged,
            },
            DecodeProgress::Ready {
                value,
                work_charged,
            } => match cursor.publish_magic_and_into_source() {
                Ok(source) => OwnedDecodeProgress::Ready {
                    source,
                    value,
                    work_charged,
                },
                Err((source, _error)) => {
                    drop(value);
                    OwnedDecodeProgress::Failed {
                        source,
                        rejection: OwnedDecodeRejection::MagicReference,
                        work_charged,
                    }
                }
            },
            DecodeProgress::Failed {
                error,
                work_charged,
            } => OwnedDecodeProgress::Failed {
                source: cursor.into_source(),
                rejection: OwnedDecodeRejection::Typed(error),
                work_charged,
            },
            DecodeProgress::Rejected {
                rejection,
                work_charged,
            } => OwnedDecodeProgress::Failed {
                source: cursor.into_source(),
                rejection,
                work_charged,
            },
        }
    }
}

/// Cursor-capacity rejection retaining the exact decode session.
pub struct OwnedDecodeCapacityFailure<T: Decode> {
    /// Exact source and semantic progress.
    pub session: OwnedDecodeSession<T>,
    /// Why cursor capacity could not grow.
    pub rejection: OwnedTermVisitCursorCapacityRejection,
}

/// One bounded source-projection outcome.
#[must_use = "pending decode work and exact source ownership must be settled"]
pub enum OwnedDecodeProgress<T: Decode> {
    /// More semantic source work remains.
    Pending {
        /// Exact retained session.
        session: OwnedDecodeSession<T>,
        /// Work charged in this slice.
        work_charged: usize,
    },
    /// The session requires source-free host capacity before retry.
    NeedCapacity {
        /// Exact retained session.
        session: OwnedDecodeSession<T>,
        /// Required capacity class.
        request: OwnedDecodeCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// The semantic source projection is complete.
    Ready {
        /// Exact source retained for messaging role selection.
        source: OwnedTerm,
        /// Fully decoded typed value.
        value: T,
        /// Work charged in this slice.
        work_charged: usize,
    },
    /// Projection failed and returned the exact source.
    Failed {
        /// Exact original source.
        source: OwnedTerm,
        /// Typed failure.
        rejection: OwnedDecodeRejection,
        /// Work charged before failure.
        work_charged: usize,
    },
}
