//! Resumable and bounded term decoding states and sessions.

use dreamvm_bif_traits::{TermDocument, TermNodeId as NodeId, TermNodeKind as NodeKind};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitCursorCapacityRejection, Pid, Port, Ref, RegionSetTermBuildRejection,
};
use erly_symbols::Atom;

use crate::traits::Decode;
use crate::types::{Bytes, ConvError};

/// Progress from one bounded typed decode workspace.
#[must_use = "typed decode progress must be resumed or settled"]
pub enum DecodeProgress<T> {
    /// More typed work remains.
    Pending {
        /// Work charged by this slice.
        work_charged: usize,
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
    /// Forward every non-final outcome unchanged and settle a `Ready` value
    /// through `ready`, which also receives the work charged by this slice.
    pub fn and_then_ready<U>(
        self,
        ready: impl FnOnce(T, usize) -> DecodeProgress<U>,
    ) -> DecodeProgress<U> {
        match self {
            Self::Pending { work_charged } => DecodeProgress::Pending { work_charged },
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
        }
    }
}

/// One-shot scalar decoder state.
#[doc(hidden)]
pub struct ScalarDecodeState {
    node: NodeId,
    terminal: bool,
}

fn begin_scalar(node: NodeId) -> ScalarDecodeState {
    ScalarDecodeState {
        node,
        terminal: false,
    }
}

macro_rules! impl_scalar_decode {
    ($ty:ty, $expected:literal, $pattern:pat => $value:expr) => {
        impl Decode for $ty {
            type State = ScalarDecodeState;

            fn begin_decode(
                _document: &TermDocument,
                node: NodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &TermDocument,
                work_budget: usize,
            ) -> DecodeProgress<Self> {
                if work_budget == 0 || state.terminal {
                    return DecodeProgress::Pending { work_charged: 0 };
                }
                state.terminal = true;
                match document.kind(state.node) {
                    Some($pattern) => DecodeProgress::Ready {
                        value: $value,
                        work_charged: 1,
                    },
                    _ => DecodeProgress::Failed {
                        error: ConvError::wrong_type($expected, document.kind_name(state.node)),
                        work_charged: 1,
                    },
                }
            }
        }
    };
}

impl_scalar_decode!(Atom, "atom", NodeKind::Atom(value) => value.clone());
impl_scalar_decode!((), "empty tuple", NodeKind::Tuple { arity: 0 } => ());
impl_scalar_decode!(Pid, "pid", NodeKind::Pid(value) => value.clone());
impl_scalar_decode!(Port, "port", NodeKind::Port(value) => value.clone());
impl_scalar_decode!(Ref, "reference", NodeKind::Reference(value) => value.clone());
impl_scalar_decode!(f64, "float", NodeKind::Float(value) => f64::from_bits(*value));
impl_scalar_decode!(f32, "float", NodeKind::Float(value) => f64::from_bits(*value) as f32);

impl Decode for bool {
    type State = ScalarDecodeState;

    fn begin_decode(_document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        Ok(begin_scalar(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 || state.terminal {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        state.terminal = true;
        match document.kind(state.node) {
            Some(NodeKind::Atom(atom)) if atom.as_str() == "true" => DecodeProgress::Ready {
                value: true,
                work_charged: 1,
            },
            Some(NodeKind::Atom(atom)) if atom.as_str() == "false" => DecodeProgress::Ready {
                value: false,
                work_charged: 1,
            },
            _ => DecodeProgress::Failed {
                error: ConvError::wrong_type(
                    "boolean atom true or false",
                    document.kind_name(state.node),
                ),
                work_charged: 1,
            },
        }
    }
}

fn decode_machine_integer<T>(
    state: &mut ScalarDecodeState,
    document: &TermDocument,
    work_budget: usize,
    expected: &'static str,
) -> DecodeProgress<T>
where
    T: TryFrom<i128>,
{
    if work_budget == 0 || state.terminal {
        return DecodeProgress::Pending { work_charged: 0 };
    }
    state.terminal = true;
    let value = match document.kind(state.node) {
        Some(NodeKind::Small(value)) => i128::from(*value),
        Some(NodeKind::BigInt { sign, limbs }) => {
            let Some([limb]) = document.limbs(*limbs) else {
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, "integer outside target range"),
                    work_charged: 1,
                };
            };
            let magnitude = i128::from(*limb);
            if matches!(sign, dreamvm_bif_traits::FragmentBigIntSign::Negative) {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => {
            return DecodeProgress::Failed {
                error: ConvError::wrong_type(expected, document.kind_name(state.node)),
                work_charged: 1,
            };
        }
    };
    match T::try_from(value) {
        Ok(value) => DecodeProgress::Ready {
            value,
            work_charged: 1,
        },
        Err(_) => DecodeProgress::Failed {
            error: ConvError::wrong_type(expected, "integer outside target range"),
            work_charged: 1,
        },
    }
}

macro_rules! impl_signed_decode {
    ($($ty:ty),* $(,)?) => {$(
        impl Decode for $ty {
            type State = ScalarDecodeState;

            fn begin_decode(
                _document: &TermDocument,
                node: NodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &TermDocument,
                work_budget: usize,
            ) -> DecodeProgress<Self> {
                decode_machine_integer(state, document, work_budget, stringify!($ty))
            }
        }
    )*};
}

impl_signed_decode!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

/// Bounded binary decoder state used by `Bytes` and `String`.
#[doc(hidden)]
pub struct BytesDecodeState {
    node: NodeId,
    offset: usize,
    bytes: Vec<u8>,
}

impl Decode for Bytes {
    type State = BytesDecodeState;

    fn begin_decode(document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        let Some((_, bit_len)) = document.binary_parts(node) else {
            return Err(ConvError::wrong_type("binary", document.kind_name(node)));
        };
        if !bit_len.is_multiple_of(8) {
            return Err(ConvError::wrong_type("whole-byte binary", "bitstring"));
        }
        Ok(Self::State {
            node,
            offset: 0,
            bytes: Vec::new(),
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let Some((source, _)) = document.binary_parts(state.node) else {
            return DecodeProgress::Failed {
                error: ConvError::wrong_type("binary", "invalid binary range"),
                work_charged: 0,
            };
        };
        let remaining = source.len().saturating_sub(state.offset);
        let chunks = remaining.div_ceil(8).min(work_budget);
        let copy_len = remaining.min(chunks.saturating_mul(8));
        if state.bytes.try_reserve(copy_len).is_err() {
            return DecodeProgress::NeedCapacity {
                work_charged: 0,
                additional: copy_len,
            };
        }
        state
            .bytes
            .extend_from_slice(&source[state.offset..state.offset + copy_len]);
        state.offset += copy_len;
        if state.offset == source.len() {
            DecodeProgress::Ready {
                value: Bytes(std::mem::take(&mut state.bytes)),
                work_charged: chunks.max(1),
            }
        } else {
            DecodeProgress::Pending {
                work_charged: chunks,
            }
        }
    }
}

/// Bounded UTF-8 string decoder state.
#[doc(hidden)]
pub struct StringDecodeState(BytesDecodeState);

impl Decode for String {
    type State = StringDecodeState;

    fn begin_decode(document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        Bytes::begin_decode(document, node).map(StringDecodeState)
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        match Bytes::resume_decode(&mut state.0, document, work_budget) {
            DecodeProgress::Pending { work_charged } => DecodeProgress::Pending { work_charged },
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
        }
    }
}

/// Bounded optional-value decoder state.
#[doc(hidden)]
pub enum OptionDecodeState<T: Decode> {
    /// The shape has not been inspected yet.
    Start(NodeId),
    /// A non-nil value is being decoded.
    Some(T::State),
    /// The value was already returned.
    Terminal,
}

impl<T: Decode> Decode for Option<T> {
    type State = OptionDecodeState<T>;

    fn begin_decode(_document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        Ok(OptionDecodeState::Start(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        if let OptionDecodeState::Start(node) = state {
            if matches!(document.kind(*node), Some(NodeKind::Atom(value)) if value.as_str() == "nil")
            {
                *state = OptionDecodeState::Terminal;
                return DecodeProgress::Ready {
                    value: None,
                    work_charged: 1,
                };
            }
            let child = match T::begin_decode(document, *node) {
                Ok(child) => child,
                Err(error) => {
                    *state = OptionDecodeState::Terminal;
                    return DecodeProgress::Failed {
                        error,
                        work_charged: 1,
                    };
                }
            };
            *state = OptionDecodeState::Some(child);
        }
        match state {
            OptionDecodeState::Some(child) => {
                match T::resume_decode(child, document, work_budget) {
                    DecodeProgress::Ready {
                        value,
                        work_charged,
                    } => {
                        *state = OptionDecodeState::Terminal;
                        DecodeProgress::Ready {
                            value: Some(value),
                            work_charged,
                        }
                    }
                    DecodeProgress::Pending { work_charged } => {
                        DecodeProgress::Pending { work_charged }
                    }
                    DecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => DecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    },
                    DecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        *state = OptionDecodeState::Terminal;
                        DecodeProgress::Failed {
                            error,
                            work_charged,
                        }
                    }
                }
            }
            OptionDecodeState::Start(_) | OptionDecodeState::Terminal => {
                DecodeProgress::Pending { work_charged: 0 }
            }
        }
    }
}

/// Bounded proper-list decoder state.
#[doc(hidden)]
pub struct VecDecodeState<T: Decode> {
    cursor: NodeId,
    head_state: Option<T::State>,
    values: Vec<T>,
    terminal: bool,
}

impl<T: Decode> Decode for Vec<T> {
    type State = VecDecodeState<T>;

    fn begin_decode(_document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        Ok(VecDecodeState {
            cursor: node,
            head_state: None,
            values: Vec::new(),
            terminal: false,
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut work_charged = 0usize;
        while work_charged < work_budget && !state.terminal {
            match document.kind(state.cursor) {
                Some(NodeKind::Nil) => {
                    state.terminal = true;
                    work_charged += 1;
                    return DecodeProgress::Ready {
                        value: std::mem::take(&mut state.values),
                        work_charged,
                    };
                }
                Some(NodeKind::Cons) => {}
                _ => {
                    state.terminal = true;
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type(
                            "proper list",
                            document.kind_name(state.cursor),
                        ),
                        work_charged: work_charged + 1,
                    };
                }
            }
            let Some(head) = document.child_at(state.cursor, 0) else {
                state.terminal = true;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing head"),
                    work_charged,
                };
            };
            let Some(tail) = document.child_at(state.cursor, 1) else {
                state.terminal = true;
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing tail"),
                    work_charged,
                };
            };
            if state.head_state.is_none() {
                if state.values.try_reserve(1).is_err() {
                    return DecodeProgress::NeedCapacity {
                        work_charged,
                        additional: 1,
                    };
                }
                match T::begin_decode(document, head) {
                    Ok(child) => state.head_state = Some(child),
                    Err(error) => {
                        state.terminal = true;
                        return DecodeProgress::Failed {
                            error,
                            work_charged,
                        };
                    }
                }
            }
            match T::resume_decode(
                state.head_state.as_mut().expect("list element decoder"),
                document,
                work_budget - work_charged,
            ) {
                DecodeProgress::Pending {
                    work_charged: child,
                } => {
                    work_charged += child;
                    return DecodeProgress::Pending { work_charged };
                }
                DecodeProgress::NeedCapacity {
                    work_charged: child,
                    additional,
                } => {
                    work_charged += child;
                    return DecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    };
                }
                DecodeProgress::Ready {
                    value,
                    work_charged: child,
                } => {
                    work_charged += child;
                    state.values.push(value);
                    state.head_state = None;
                    state.cursor = tail;
                }
                DecodeProgress::Failed {
                    error,
                    work_charged: child,
                } => {
                    state.terminal = true;
                    return DecodeProgress::Failed {
                        error,
                        work_charged: work_charged + child,
                    };
                }
            }
        }
        DecodeProgress::Pending { work_charged }
    }
}

/// Bounded generic map decoder state over one retained semantic document.
#[doc(hidden)]
pub struct HashMapDecodeState<K: Decode, V: Decode, S> {
    cursor: Option<NodeId>,
    remaining: usize,
    key_state: Option<K::State>,
    value_state: Option<V::State>,
    key: Option<K>,
    value: Option<V>,
    values: Option<std::collections::HashMap<K, V, S>>,
}

impl<K, V, S> Decode for std::collections::HashMap<K, V, S>
where
    K: Decode + Eq + std::hash::Hash,
    V: Decode,
    S: std::hash::BuildHasher + Default,
{
    type State = HashMapDecodeState<K, V, S>;

    fn begin_decode(document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError> {
        let remaining = document
            .map_pair_count(node)
            .ok_or_else(|| ConvError::wrong_type("map", document.kind_name(node)))?;
        Ok(HashMapDecodeState {
            cursor: document.first_child(node),
            remaining,
            key_state: None,
            value_state: None,
            key: None,
            value: None,
            values: Some(std::collections::HashMap::with_hasher(S::default())),
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        let mut work_charged = 0;
        while work_charged < work_budget && state.values.is_some() {
            if state.remaining == 0 {
                if state.cursor.is_some() {
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type("complete map", "extra child"),
                        work_charged: work_charged + 1,
                    };
                }
                return DecodeProgress::Ready {
                    value: state.values.take().expect("active map decoder"),
                    work_charged: work_charged + 1,
                };
            }
            let Some(cursor) = state.cursor else {
                return DecodeProgress::Failed {
                    error: ConvError::wrong_type("complete map", "missing child"),
                    work_charged: work_charged + 1,
                };
            };
            if state.value.is_some() {
                // Capacity was admitted before either child began. No child
                // decoder or user output is replayed when storage refuses.
                state.values.as_mut().expect("active map decoder").insert(
                    state.key.take().expect("decoded map key"),
                    state.value.take().expect("decoded map value"),
                );
                state.cursor = document.next_sibling(cursor);
                state.remaining -= 1;
                work_charged += 1;
                continue;
            }
            if state.key.is_none() {
                if state.key_state.is_none() {
                    if state
                        .values
                        .as_mut()
                        .expect("active map decoder")
                        .try_reserve(1)
                        .is_err()
                    {
                        return DecodeProgress::NeedCapacity {
                            work_charged,
                            additional: 1,
                        };
                    }
                    state.key_state = match K::begin_decode(document, cursor) {
                        Ok(child) => Some(child),
                        Err(error) => {
                            return DecodeProgress::Failed {
                                error,
                                work_charged: work_charged + 1,
                            };
                        }
                    };
                    work_charged += 1;
                    continue;
                }
                match K::resume_decode(
                    state.key_state.as_mut().expect("map key decoder"),
                    document,
                    work_budget - work_charged,
                ) {
                    DecodeProgress::Ready {
                        value,
                        work_charged: child,
                    } => {
                        state.key = Some(value);
                        state.key_state = None;
                        work_charged += child;
                    }
                    DecodeProgress::Pending {
                        work_charged: child,
                    } => {
                        return DecodeProgress::Pending {
                            work_charged: work_charged + child,
                        };
                    }
                    DecodeProgress::NeedCapacity {
                        work_charged: child,
                        additional,
                    } => {
                        return DecodeProgress::NeedCapacity {
                            work_charged: work_charged + child,
                            additional,
                        };
                    }
                    DecodeProgress::Failed {
                        error,
                        work_charged: child,
                    } => {
                        return DecodeProgress::Failed {
                            error,
                            work_charged: work_charged + child,
                        };
                    }
                }
                continue;
            }
            if state.value_state.is_none() {
                let Some(value_node) = document.next_sibling(cursor) else {
                    return DecodeProgress::Failed {
                        error: ConvError::wrong_type("complete map", "missing value"),
                        work_charged: work_charged + 1,
                    };
                };
                state.value_state = match V::begin_decode(document, value_node) {
                    Ok(child) => Some(child),
                    Err(error) => {
                        return DecodeProgress::Failed {
                            error,
                            work_charged: work_charged + 1,
                        };
                    }
                };
                state.cursor = Some(value_node);
                work_charged += 1;
                continue;
            }
            match V::resume_decode(
                state.value_state.as_mut().expect("map value decoder"),
                document,
                work_budget - work_charged,
            ) {
                DecodeProgress::Ready {
                    value,
                    work_charged: child,
                } => {
                    state.value = Some(value);
                    state.value_state = None;
                    work_charged += child;
                }
                DecodeProgress::Pending {
                    work_charged: child,
                } => {
                    return DecodeProgress::Pending {
                        work_charged: work_charged + child,
                    };
                }
                DecodeProgress::NeedCapacity {
                    work_charged: child,
                    additional,
                } => {
                    return DecodeProgress::NeedCapacity {
                        work_charged: work_charged + child,
                        additional,
                    };
                }
                DecodeProgress::Failed {
                    error,
                    work_charged: child,
                } => {
                    return DecodeProgress::Failed {
                        error,
                        work_charged: work_charged + child,
                    };
                }
            }
        }
        DecodeProgress::Pending { work_charged }
    }
}

macro_rules! impl_tuple_decode {
    ($state:ident; $(($ty:ident, $index:tt)),+ $(,)?) => {
        /// Bounded tuple decoder state.
        #[doc(hidden)]
        pub struct $state<$($ty: Decode),+> {
            nodes: [NodeId; impl_tuple_decode!(@count $($ty),+)],
            phase: usize,
            states: ($(Option<$ty::State>,)+),
            values: ($(Option<$ty>,)+),
        }

        impl<$($ty: Decode),+> Decode for ($($ty,)+) {
            type State = $state<$($ty),+>;

            fn begin_decode(
                document: &TermDocument,
                node: NodeId,
            ) -> Result<Self::State, ConvError> {
                const ARITY: usize = impl_tuple_decode!(@count $($ty),+);
                let Some(NodeKind::Tuple { arity: ARITY }) = document.kind(node) else {
                    return Err(ConvError::wrong_type("tuple", document.kind_name(node)));
                };
                Ok($state {
                    nodes: [$(document.child_at(node, $index).ok_or_else(||
                        ConvError::wrong_type("complete tuple", "missing tuple field")
                    )?,)+],
                    phase: 0,
                    states: ($(None::<$ty::State>,)+),
                    values: ($(None::<$ty>,)+),
                })
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &TermDocument,
                work_budget: usize,
            ) -> DecodeProgress<Self> {
                let mut work_charged = 0usize;
                while work_charged < work_budget {
                    $(
                        if state.phase == $index {
                            if state.states.$index.is_none() {
                                match $ty::begin_decode(document, state.nodes[$index]) {
                                    Ok(child) => state.states.$index = Some(child),
                                    Err(error) => return DecodeProgress::Failed {
                                        error,
                                        work_charged,
                                    },
                                }
                            }
                            let remaining = work_budget - work_charged;
                            match $ty::resume_decode(
                                state.states.$index.as_mut().expect("tuple field decoder"),
                                document,
                                remaining,
                            ) {
                                DecodeProgress::Pending { work_charged: child } => {
                                    work_charged += child;
                                    return DecodeProgress::Pending { work_charged };
                                }
                                DecodeProgress::NeedCapacity {
                                    work_charged: child,
                                    additional,
                                } => {
                                    work_charged += child;
                                    return DecodeProgress::NeedCapacity {
                                        work_charged,
                                        additional,
                                    };
                                }
                                DecodeProgress::Ready {
                                    value,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    state.values.$index = Some(value);
                                    state.states.$index = None;
                                    state.phase += 1;
                                }
                                DecodeProgress::Failed {
                                    error,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    return DecodeProgress::Failed {
                                        error,
                                        work_charged,
                                    };
                                }
                            }
                        }
                    )+
                    if state.phase == impl_tuple_decode!(@count $($ty),+) {
                        return DecodeProgress::Ready {
                            value: ($(state.values.$index.take().expect("decoded tuple field"),)+),
                            work_charged,
                        };
                    }
                }
                DecodeProgress::Pending { work_charged }
            }
        }
    };
    (@count $head:ident $(,$tail:ident)*) => {
        1usize $(+ { let _ = stringify!($tail); 1usize })*
    };
}

impl_tuple_decode!(TupleDecodeState1; (A, 0));
impl_tuple_decode!(TupleDecodeState2; (A, 0), (B, 1));
impl_tuple_decode!(TupleDecodeState3; (A, 0), (B, 1), (C, 2));
impl_tuple_decode!(TupleDecodeState4; (A, 0), (B, 1), (C, 2), (D, 3));
impl_tuple_decode!(TupleDecodeState5; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
impl_tuple_decode!(TupleDecodeState6; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
impl_tuple_decode!(TupleDecodeState7; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));

/// Alias for [`VecDecodeState`].
pub type ListDecodeState<T> = VecDecodeState<T>;

/// Alias for [`HashMapDecodeState`].
pub type MapEntryDecodeState<K, V, S> = HashMapDecodeState<K, V, S>;

/// Why one bounded owned decode could not finish.
#[derive(Debug)]
pub enum OwnedDecodeRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The destination semantic document rejected the event stream.
    Document(dreamvm_bif_traits::TermDocumentRejection),
    /// Host-only traversal or semantic output storage was unavailable.
    Storage,
    /// The immutable source failed its sealed projection contract.
    Projection,
    /// A resource reached a source-free decoder rather than the exact
    /// top-level resource decoder.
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

enum OwnedDecodePhase<T: Decode> {
    Visiting(OwnedTermDocumentSession),
    Decoding {
        source: OwnedTerm,
        document: TermDocument,
        state: T::State,
    },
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
            phase: OwnedDecodePhase::Visiting(OwnedTermDocumentSession::new(source)),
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
        match self.phase {
            OwnedDecodePhase::Visiting(session) => session.into_source(),
            OwnedDecodePhase::Decoding { source, .. } => source,
        }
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
        match self.phase {
            OwnedDecodePhase::Visiting(session) => {
                match session.reserve_cursor_capacity(required) {
                    Ok(session) => Ok(Self {
                        phase: OwnedDecodePhase::Visiting(session),
                    }),
                    Err(failure) => Err(OwnedDecodeCapacityFailure {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting(failure.session),
                        },
                        rejection: failure.rejection,
                    }),
                }
            }
            phase @ OwnedDecodePhase::Decoding { .. } => Err(OwnedDecodeCapacityFailure {
                session: Self { phase },
                rejection: OwnedTermVisitCursorCapacityRejection::Terminal,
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
        match self.phase {
            OwnedDecodePhase::Visiting(session) => {
                if let Some(decoded) = T::decode_owned_root(session.source()) {
                    let source = session.into_source();
                    return match decoded {
                        Ok(value) => OwnedDecodeProgress::Ready {
                            source,
                            value,
                            work_charged: 1,
                        },
                        Err(rejection) => OwnedDecodeProgress::Failed {
                            source,
                            rejection,
                            work_charged: 1,
                        },
                    };
                }
                match session.resume(work_budget) {
                    OwnedTermDocumentProgress::Pending {
                        session,
                        work_charged,
                    } => OwnedDecodeProgress::Pending {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting(session),
                        },
                        work_charged,
                    },
                    OwnedTermDocumentProgress::NeedCapacity {
                        session,
                        request,
                        work_charged,
                    } => OwnedDecodeProgress::NeedCapacity {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting(session),
                        },
                        request: match request {
                            OwnedTermDocumentCapacityRequest::CursorWork(required) => {
                                OwnedDecodeCapacityRequest::CursorWork(required)
                            }
                            OwnedTermDocumentCapacityRequest::DocumentWork(required) => {
                                OwnedDecodeCapacityRequest::DocumentWork(required)
                            }
                        },
                        work_charged,
                    },
                    OwnedTermDocumentProgress::Ready {
                        source,
                        document,
                        work_charged,
                    } => match T::begin_decode(&document, document.root()) {
                        Ok(state) => OwnedDecodeProgress::Pending {
                            session: Self {
                                phase: OwnedDecodePhase::Decoding {
                                    source,
                                    document,
                                    state,
                                },
                            },
                            work_charged,
                        },
                        Err(error) => OwnedDecodeProgress::Failed {
                            source,
                            rejection: OwnedDecodeRejection::Typed(error),
                            work_charged,
                        },
                    },
                    OwnedTermDocumentProgress::Failed {
                        source,
                        rejection,
                        work_charged,
                    } => OwnedDecodeProgress::Failed {
                        source,
                        rejection: OwnedDecodeRejection::from(rejection),
                        work_charged,
                    },
                }
            }
            OwnedDecodePhase::Decoding {
                source,
                document,
                mut state,
            } => match T::resume_decode(&mut state, &document, work_budget) {
                DecodeProgress::Pending { work_charged } => OwnedDecodeProgress::Pending {
                    session: Self {
                        phase: OwnedDecodePhase::Decoding {
                            source,
                            document,
                            state,
                        },
                    },
                    work_charged,
                },
                DecodeProgress::NeedCapacity {
                    work_charged,
                    additional,
                } => OwnedDecodeProgress::NeedCapacity {
                    session: Self {
                        phase: OwnedDecodePhase::Decoding {
                            source,
                            document,
                            state,
                        },
                    },
                    request: OwnedDecodeCapacityRequest::TypedOutput(additional),
                    work_charged,
                },
                DecodeProgress::Ready {
                    value,
                    work_charged,
                } => OwnedDecodeProgress::Ready {
                    source,
                    value,
                    work_charged,
                },
                DecodeProgress::Failed {
                    error,
                    work_charged,
                } => OwnedDecodeProgress::Failed {
                    source,
                    rejection: OwnedDecodeRejection::Typed(error),
                    work_charged,
                },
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
