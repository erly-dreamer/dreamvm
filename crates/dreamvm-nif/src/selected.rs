//! Destination-neutral typed conversion over canonical owned terms.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_term::{
    BuiltTerm, MagicPayload, OwnedBinaryBytes, OwnedBitstringBytes, OwnedTermBoundedVisitEvent,
    OwnedTermBoundedVisitor, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, PreparedTermBuildPlan,
    RegionSetTermBuildRejection, TermBuildRootCohort, TermBuilder, VmIdentityDomain,
};
use erly_symbols::Atom;

pub use crate::imports::ImportError;
pub use dreamvm_error::Class as ExceptionClass;
pub use dreamvm_term::{CanonicalMapBuildBudget, OwnedTerm, Pid, Port, Ref, ResourceRef};
#[doc(hidden)]
pub use inventory;

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{beam_module, resource};
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
    ResourceState, resource_info_all, resource_info_one,
};

/// An arbitrary-precision integer for values outside Rust's primitive ranges.
pub use num_bigint::BigInt;

/// A BEAM exception owned independently of the process that raised it.
///
/// Display prints the exception class and a human-readable semantic reason.
/// Formatting is bounded and reports truncation or unavailable projection
/// explicitly. Lists may use cons notation; opaque identities use the canonical
/// identity types' diagnostic notation. The exact reason and stacktrace remain
/// available independently of this display.
#[derive(Debug, Clone)]
pub struct BeamException {
    /// Whether the runner raised an `error`, `exit`, or `throw`.
    pub class: ExceptionClass,
    /// Exact canonical exception reason.
    pub reason: OwnedTerm,
    /// Exact canonical stacktrace supplied by the runner.
    pub stacktrace: OwnedTerm,
}

impl std::fmt::Display for BeamException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:", self.class.as_str())?;
        crate::exception_format::reason(&self.reason, formatter)
    }
}

impl std::error::Error for BeamException {}

/// Write a bounded human-readable diagnostic over an immutable owned reason.
///
/// This uses the same limits and unavailable markers as [`BeamException`]'s
/// display. It preserves the source and does not export resource identities.
///
/// # Errors
/// Returns the destination formatter's error if writing the diagnostic fails.
#[doc(hidden)]
pub fn format_owned_reason(
    reason: &OwnedTerm,
    formatter: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    crate::exception_format::reason(reason, formatter)
}

/// Runtime helpers used by selected derive expansions.
#[doc(hidden)]
pub mod __private {
    /// Resource derives use the defining crate through this stable path.
    pub use dreamvm_resources as resources;
    pub use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};
    pub use erly_symbols::Atom;

    /// Construct one compile-time-bounded protocol atom.
    #[must_use]
    pub fn known_atom(name: &'static str) -> Atom {
        Atom::known(name)
    }
}

/// Typed selected codec failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvError {
    expected: &'static str,
    observed: &'static str,
}

impl ConvError {
    /// Build one selected shape mismatch without exposing a resident view.
    #[doc(hidden)]
    pub fn wrong_type(expected: &'static str, observed: &'static str) -> Self {
        Self { expected, observed }
    }
}

impl std::fmt::Display for ConvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "expected {}, observed {}",
            self.expected, self.observed
        )
    }
}

impl std::error::Error for ConvError {}

/// Opaque destination-plan encoding context used by selected codec impls.
#[doc(hidden)]
pub struct SelectedEncodeContext<'build, 'roles> {
    builder: &'roles mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
    owned_roles: &'roles mut Vec<OwnedTerm>,
    identity_domain: Option<&'roles VmIdentityDomain>,
}

impl<'build> SelectedEncodeContext<'build, '_> {
    /// Retain one canonical owned graph as the next imported role.
    ///
    /// # Errors
    ///
    /// Returns `InvalidBuiltTerm` if its declared role root is absent, or the
    /// builder rejection if that root cannot enter this plan.
    pub fn owned_role(
        &mut self,
        role: OwnedTerm,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let ordinal = self.owned_roles.len();
        let root = self
            .roots
            .get(ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.owned_roles.push(role);
        self.builder.existing(root)
    }

    /// Stage one canonical atom.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if atom storage cannot be admitted.
    pub fn atom(&mut self, value: Atom) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.atom(value)
    }

    /// Stage canonical nil.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if plan storage cannot be admitted.
    pub fn nil(&mut self) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.nil()
    }

    /// Stage one signed machine integer.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if integer storage cannot be admitted.
    pub fn signed(&mut self, value: i64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.signed_integer(value)
    }

    /// Stage one unsigned machine integer.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if integer storage cannot be admitted.
    pub fn unsigned(
        &mut self,
        value: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.unsigned_integer(value)
    }

    /// Stage one arbitrary-precision integer.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if integer storage cannot be admitted.
    pub fn bigint(
        &mut self,
        value: BigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.bigint(value)
    }

    /// Stage one finite BEAM float.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection for a non-finite value or unavailable
    /// plan storage.
    pub fn float(&mut self, value: f64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.float(value)
    }

    /// Stage one process identity.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if identity storage cannot be admitted.
    pub fn pid(&mut self, value: Pid) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let value = match self.identity_domain {
            Some(domain) if value.is_internal() && value.local_parts(domain).is_none() => {
                Pid::external(value.to_erly())
                    .retained_in(domain)
                    .map_err(|error| match error {
                        dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                            RegionSetTermBuildRejection::Capacity
                        }
                        _ => RegionSetTermBuildRejection::PidIdentity,
                    })?
            }
            Some(domain) => value.retained_in(domain).map_err(|error| match error {
                dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                    RegionSetTermBuildRejection::Capacity
                }
                _ => RegionSetTermBuildRejection::PidIdentity,
            })?,
            None => value,
        };
        self.builder.pid(value)
    }

    /// Stage one reference identity.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if identity storage cannot be admitted.
    pub fn reference(
        &mut self,
        value: Ref,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let value = match self.identity_domain {
            Some(domain) if value.is_internal() && value.local_parts(domain).is_none() => {
                Ref::external(value.to_erly())
                    .retained_in(domain)
                    .map_err(|error| match error {
                        dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                            RegionSetTermBuildRejection::Capacity
                        }
                        _ => RegionSetTermBuildRejection::RefIdentity,
                    })?
            }
            Some(domain) => value.retained_in(domain).map_err(|error| match error {
                dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                    RegionSetTermBuildRejection::Capacity
                }
                _ => RegionSetTermBuildRejection::RefIdentity,
            })?,
            None => value,
        };
        self.builder.reference(value)
    }

    /// Stage one purpose-owned magic-reference identity and payload.
    ///
    /// The payload remains inside this destination-neutral build until the
    /// scheduler installs its exact resident descriptor. This narrow facade
    /// lets an owning higher layer define a semantic message without exposing
    /// the selected [`TermBuilder`] or constructing a raw term carrier.
    #[doc(hidden)]
    pub fn magic_reference(
        &mut self,
        identity: Ref,
        payload: MagicPayload,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.magic_reference(identity, payload)
    }

    /// Stage one port identity.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if identity storage cannot be admitted.
    pub fn port(&mut self, value: Port) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let value = match self.identity_domain {
            Some(domain) if value.is_internal() && value.local_parts(domain).is_none() => {
                Port::external(value.to_erly())
                    .retained_in(domain)
                    .map_err(|error| match error {
                        dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                            RegionSetTermBuildRejection::Capacity
                        }
                        _ => RegionSetTermBuildRejection::PortIdentity,
                    })?
            }
            Some(domain) => value.retained_in(domain).map_err(|error| match error {
                dreamvm_term::IdentityClassificationError::NodeEntryCapacity => {
                    RegionSetTermBuildRejection::Capacity
                }
                _ => RegionSetTermBuildRejection::PortIdentity,
            })?,
            None => value,
        };
        self.builder.port(value)
    }

    /// Stage one whole-byte binary.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if binary storage cannot be admitted.
    pub fn binary(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.binary(OwnedBinaryBytes::from_vec(bytes))
    }

    /// Stage one binary or partial bitstring from canonical host bytes.
    fn bitstring(
        &mut self,
        bytes: Vec<u8>,
        bit_len: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let payload = OwnedBitstringBytes::try_from_vec(bytes, bit_len)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.builder.bitstring(payload)
    }

    /// Stage one cons cell.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if either child belongs to another plan
    /// or cons storage cannot be admitted.
    pub fn cons(
        &mut self,
        head: BuiltTerm<'build>,
        tail: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.cons(head, tail)
    }

    /// Stage one tuple.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if a field belongs to another plan or
    /// tuple storage cannot be admitted.
    pub fn tuple(
        &mut self,
        fields: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.tuple(fields)
    }

    /// Stage one canonical atom-keyed map.
    ///
    /// # Errors
    ///
    /// Returns the builder rejection if a value belongs to another plan or
    /// map preparation cannot be admitted.
    pub fn ordered_atom_map(
        &mut self,
        pairs: &[(Atom, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.ordered_atom_map(pairs)
    }

    /// Stage one bounded canonical map without exposing the underlying builder.
    #[doc(hidden)]
    pub fn canonical_map(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        budget: CanonicalMapBuildBudget,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.canonical_map(pairs, budget)
    }

    fn external_fun(
        &mut self,
        module: Atom,
        function: Atom,
        arity: u32,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.external_fun(module, function, arity)
    }

    #[allow(clippy::too_many_arguments)]
    fn local_fun(
        &mut self,
        module: Atom,
        function: Atom,
        creator: dreamvm_term::Pid,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
        environment: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.loaded_local_fun(
            module,
            function,
            creator,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
            new_uniq,
            environment,
        )
    }

    fn native_record(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder
            .native_record(module, name, is_exported, fields)
    }
}

/// Encode one Rust value into a destination-neutral selected build recipe.
pub trait Encode {
    /// Exact number of owned graph roles this value contributes.
    fn selected_owned_role_count(&self) -> usize {
        0
    }

    /// Stage this value in one destination-neutral semantic plan.
    ///
    /// # Errors
    ///
    /// Returns a build rejection if the value cannot be represented or its
    /// destination-neutral plan storage cannot be admitted.
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>;
}

impl<T: Encode + ?Sized> Encode for &T {
    fn selected_owned_role_count(&self) -> usize {
        T::selected_owned_role_count(*self)
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        T::encode_selected(*self, context)
    }
}

impl Encode for Arc<dreamvm_bif_traits::NifCallTermDocument> {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        encode_nif_call_term(self, context)
    }
}

#[derive(Clone, Copy)]
enum NifCallBuildSource<'a> {
    Call(&'a dreamvm_bif_traits::NifCallTermDocument),
    FlatList(
        &'a [Arc<dreamvm_bif_traits::NifCallTermDocument>],
        &'a dreamvm_bif_traits::NifCallTermDocument,
    ),
    Bounded(
        &'a dreamvm_bif_traits::NifLoadTermDocument,
        dreamvm_bif_traits::NifLoadTermNodeId,
    ),
}

impl<'a> NifCallBuildSource<'a> {
    fn normalize(mut self) -> Self {
        loop {
            match self {
                Self::Call(dreamvm_bif_traits::NifCallTermDocument::Bounded { document, node }) => {
                    return Self::Bounded(document, *node);
                }
                Self::Call(dreamvm_bif_traits::NifCallTermDocument::FlatList(list))
                    if list.remaining_heads().is_empty() =>
                {
                    self = Self::Call(list.final_tail());
                }
                Self::FlatList([], tail) => self = Self::Call(tail),
                _ => return self,
            }
        }
    }

    fn bounded(
        self,
    ) -> Option<(
        &'a dreamvm_bif_traits::NifLoadTermDocument,
        dreamvm_bif_traits::NifLoadTermNodeId,
    )> {
        match self {
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::Bounded { document, node }) => {
                Some((document, *node))
            }
            Self::Bounded(document, node) => Some((document, node)),
            _ => None,
        }
    }

    fn child(self, index: usize) -> Option<Self> {
        match self {
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::Tuple(fields)) => {
                fields.get(index).map(|field| Self::Call(field))
            }
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::Cons(head, tail)) => match index {
                0 => Some(Self::Call(head)),
                1 => Some(Self::Call(tail)),
                _ => None,
            },
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::FlatList(list)) => {
                Self::FlatList(list.remaining_heads(), list.final_tail()).child(index)
            }
            Self::FlatList(heads, tail) => {
                if let Some((head, rest)) = heads.split_first() {
                    match index {
                        0 => Some(Self::Call(head)),
                        1 if rest.is_empty() => Some(Self::Call(tail)),
                        1 => Some(Self::FlatList(rest, tail)),
                        _ => None,
                    }
                } else {
                    Self::Call(tail).child(index)
                }
            }
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::Map(pairs)) => {
                let (key, value) = pairs.get(index / 2)?;
                Some(Self::Call(if index.is_multiple_of(2) {
                    key
                } else {
                    value
                }))
            }
            Self::Call(dreamvm_bif_traits::NifCallTermDocument::Bounded { document, node }) => {
                Some(Self::Bounded(document, document.child_at(*node, index)?))
            }
            Self::Bounded(document, node) => {
                Some(Self::Bounded(document, document.child_at(node, index)?))
            }
            _ => None,
        }
    }

    fn child_count(self) -> Option<usize> {
        use dreamvm_bif_traits::NifLoadTermNodeKind as Kind;
        if let Self::Call(document) = self {
            match document {
                dreamvm_bif_traits::NifCallTermDocument::Tuple(fields) => {
                    return Some(fields.len());
                }
                dreamvm_bif_traits::NifCallTermDocument::Cons(_, _) => return Some(2),
                dreamvm_bif_traits::NifCallTermDocument::FlatList(list)
                    if !list.remaining_heads().is_empty() =>
                {
                    return Some(2);
                }
                dreamvm_bif_traits::NifCallTermDocument::Map(pairs) => {
                    return pairs.len().checked_mul(2);
                }
                _ => {}
            }
        }
        if matches!(self, Self::FlatList(heads, _) if !heads.is_empty()) {
            return Some(2);
        }
        let (document, node) = self.bounded()?;
        match document.kind(node)? {
            Kind::Tuple { arity } => Some(*arity),
            Kind::Cons => Some(2),
            Kind::Map { pair_count } => pair_count.checked_mul(2),
            Kind::Fun(header) => Some(header.env_len),
            Kind::NativeRecord { field_names, .. } => {
                Some(document.native_field_names(*field_names)?.len())
            }
            _ => None,
        }
    }
}

enum NifCallBuildWork<'a> {
    Visit(NifCallBuildSource<'a>),
    Finish {
        source: NifCallBuildSource<'a>,
        child_count: usize,
    },
}

const NIF_CALL_MAP_MAX_PAIRS: usize = 4_096;
const NIF_CALL_MAP_MAX_COMPARISONS: usize = 131_072;
const NIF_CALL_MAP_MAX_SEMANTIC_WORK: usize = 16 * 1024 * 1024;
const NIF_CALL_MAP_SEMANTIC_WORKSPACE_BYTES: usize = 8 * 1024 * 1024;

fn encode_nif_call_term<'build>(
    source: &dreamvm_bif_traits::NifCallTermDocument,
    context: &mut SelectedEncodeContext<'build, '_>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    use dreamvm_bif_traits::{
        NifCallTermDocument as CallDocument, NifLoadBigIntSign, NifLoadFunKind,
        NifLoadTermNodeKind as Kind,
    };

    let mut work = vec![NifCallBuildWork::Visit(NifCallBuildSource::Call(source))];
    let mut built = Vec::new();
    while let Some(step) = work.pop() {
        match step {
            NifCallBuildWork::Visit(source) => {
                let source = source.normalize();
                if let Some(child_count) = source.child_count() {
                    work.try_reserve(child_count.saturating_add(1))
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    work.push(NifCallBuildWork::Finish {
                        source,
                        child_count,
                    });
                    for index in (0..child_count).rev() {
                        work.push(NifCallBuildWork::Visit(
                            source
                                .child(index)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        ));
                    }
                    continue;
                }

                let value = match source {
                    NifCallBuildSource::Call(source) => match source {
                        CallDocument::Integer(value) => context.bigint(value.clone())?,
                        CallDocument::Atom(atom) => context.atom(atom.clone())?,
                        CallDocument::Float(bits) => context.float(f64::from_bits(*bits))?,
                        CallDocument::Binary(bytes) => context.binary(bytes.to_vec())?,
                        CallDocument::NativeResourceBinary(lease) => {
                            context.builder.native_resource_binary(lease.clone())?
                        }
                        CallDocument::RetainedBinary(range) => {
                            context.builder.retained_binary_range(range)?
                        }
                        CallDocument::Pid(pid) => context.pid(pid.clone())?,
                        CallDocument::Port(port) => context.port(port.clone())?,
                        CallDocument::Reference(reference) => {
                            context.reference(reference.clone())?
                        }
                        CallDocument::MagicReference { identity, payload } => {
                            context.magic_reference(identity.clone(), payload.clone())?
                        }
                        CallDocument::Nil => context.nil()?,
                        CallDocument::Tuple(_)
                        | CallDocument::Cons(_, _)
                        | CallDocument::FlatList(_)
                        | CallDocument::Map(_)
                        | CallDocument::Bounded { .. } => {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                    },
                    NifCallBuildSource::FlatList(_, _) => {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    NifCallBuildSource::Bounded(document, node) => {
                        match document
                            .kind(node)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        {
                            Kind::Small(value) => context.signed(*value)?,
                            Kind::Atom(atom) => context.atom(atom.clone())?,
                            Kind::Nil => context.nil()?,
                            Kind::Float(bits) => context.float(f64::from_bits(*bits))?,
                            Kind::BigInt { sign, limbs } => {
                                let mut value = BigInt::from(0_u8);
                                for limb in document
                                    .limbs(*limbs)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                                    .iter()
                                    .rev()
                                {
                                    value = (value << 64) + BigInt::from(*limb);
                                }
                                if matches!(sign, NifLoadBigIntSign::Negative) {
                                    value = -value;
                                }
                                context.bigint(value)?
                            }
                            Kind::Reference(identity) => context.reference(identity.clone())?,
                            Kind::Port(identity) => context.port(identity.clone())?,
                            Kind::Pid(identity) => context.pid(identity.clone())?,
                            Kind::Binary { bytes, bit_len } => context.bitstring(
                                document
                                    .bytes(*bytes)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                                    .to_vec(),
                                *bit_len,
                            )?,
                            Kind::RetainedBinary(range) => {
                                context.builder.retained_binary_range(range)?
                            }
                            Kind::Tuple { .. }
                            | Kind::Cons
                            | Kind::Map { .. }
                            | Kind::Fun(_)
                            | Kind::NativeRecord { .. } => {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                        }
                    }
                };
                built
                    .try_reserve(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                built.push(value);
            }
            NifCallBuildWork::Finish {
                source,
                child_count,
            } => {
                let start = built
                    .len()
                    .checked_sub(child_count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let children: Vec<_> = built.drain(start..).collect();
                let value = if matches!(source, NifCallBuildSource::Call(CallDocument::Tuple(_))) {
                    context.tuple(&children)?
                } else if matches!(
                    source,
                    NifCallBuildSource::Call(CallDocument::Cons(_, _))
                        | NifCallBuildSource::Call(CallDocument::FlatList(_))
                        | NifCallBuildSource::FlatList(_, _)
                ) {
                    if children.len() != 2 {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    context.cons(children[0], children[1])?
                } else if let NifCallBuildSource::Call(CallDocument::Map(pairs)) = source {
                    if pairs
                        .len()
                        .checked_mul(2)
                        .is_none_or(|count| children.len() != count)
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let pairs: Vec<_> = children
                        .chunks_exact(2)
                        .map(|pair| (pair[0], pair[1]))
                        .collect();
                    context.canonical_map(
                        &pairs,
                        CanonicalMapBuildBudget::new(
                            NIF_CALL_MAP_MAX_PAIRS,
                            NIF_CALL_MAP_MAX_COMPARISONS,
                            NIF_CALL_MAP_MAX_SEMANTIC_WORK,
                            NIF_CALL_MAP_SEMANTIC_WORKSPACE_BYTES,
                        ),
                    )?
                } else {
                    let (document, node) = source
                        .bounded()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    match document
                        .kind(node)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    {
                        Kind::Tuple { .. } => context.tuple(&children)?,
                        Kind::Cons if children.len() == 2 => {
                            context.cons(children[0], children[1])?
                        }
                        Kind::Map { pair_count }
                            if pair_count
                                .checked_mul(2)
                                .is_some_and(|count| children.len() == count) =>
                        {
                            let pairs: Vec<_> = children
                                .chunks_exact(2)
                                .map(|pair| (pair[0], pair[1]))
                                .collect();
                            context.canonical_map(
                                &pairs,
                                CanonicalMapBuildBudget::new(
                                    NIF_CALL_MAP_MAX_PAIRS,
                                    NIF_CALL_MAP_MAX_COMPARISONS,
                                    NIF_CALL_MAP_MAX_SEMANTIC_WORK,
                                    NIF_CALL_MAP_SEMANTIC_WORKSPACE_BYTES,
                                ),
                            )?
                        }
                        Kind::Fun(header) => match header.kind {
                            NifLoadFunKind::External if children.is_empty() => context
                                .external_fun(
                                    header.module.clone(),
                                    header.function.clone(),
                                    header.arity,
                                )?,
                            NifLoadFunKind::Local => context.local_fun(
                                header.module.clone(),
                                header.function.clone(),
                                header
                                    .creator
                                    .clone()
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                                header.arity,
                                header.fun_label,
                                header.index,
                                header.old_index,
                                header.old_uniq,
                                header.new_uniq,
                                &children,
                            )?,
                            NifLoadFunKind::External => {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                        },
                        Kind::NativeRecord {
                            module,
                            name,
                            is_exported,
                            field_names,
                        } => {
                            let names = document
                                .native_field_names(*field_names)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            if names.len() != children.len() {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            let mut fields = Vec::new();
                            fields
                                .try_reserve_exact(names.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for (ordinal, field_name) in names.iter().enumerate() {
                                let value_ordinal = match document.native_record_atom_indices(node)
                                {
                                    Some((field_indices, value_indices)) => {
                                        let field_index = field_indices
                                            .get(ordinal)
                                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                        value_indices
                                            .iter()
                                            .position(|index| index == field_index)
                                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                                    }
                                    None => ordinal,
                                };
                                let value = *children
                                    .get(value_ordinal)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                fields.push((context.atom(field_name.clone())?, value));
                            }
                            let module = context.atom(module.clone())?;
                            let name = context.atom(name.clone())?;
                            context.native_record(module, name, *is_exported, &fields)?
                        }
                        _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                    }
                };
                built.push(value);
            }
        }
    }

    if built.len() == 1 {
        Ok(built.pop().expect("one completed callback document root"))
    } else {
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    }
}

const SELECTED_SEMANTIC_TERM_DOCUMENT_SLICE_WORK: usize = 256;
const SELECTED_SEMANTIC_TERM_DOCUMENT_MAX_WORK: usize = 16 * 1024 * 1024;

/// One source-free canonical selected term document.
///
/// This carrier owns only immutable host data and canonical identities. It
/// contains no process word, RegionSet, heap owner, or runtime capability.
/// Equality, ordering, hashing, and selected encoding compare the represented
/// BEAM value rather than the document's physical layout.
#[derive(Clone)]
#[doc(hidden)]
pub struct SelectedSemanticTermDocument(dreamvm_bif_traits::NifCallTermDocument);

impl SelectedSemanticTermDocument {
    fn from_projected(document: dreamvm_bif_traits::NifLoadTermDocument) -> Self {
        let node = document.root();
        Self(dreamvm_bif_traits::NifCallTermDocument::Bounded {
            document: Arc::new(document),
            node,
        })
    }
}

impl std::fmt::Debug for SelectedSemanticTermDocument {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedSemanticTermDocument")
            .field("kind", &self.0.kind_name())
            .finish_non_exhaustive()
    }
}

impl PartialEq for SelectedSemanticTermDocument {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for SelectedSemanticTermDocument {}

impl PartialOrd for SelectedSemanticTermDocument {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SelectedSemanticTermDocument {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl std::hash::Hash for SelectedSemanticTermDocument {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0, state);
    }
}

impl From<Atom> for SelectedSemanticTermDocument {
    fn from(atom: Atom) -> Self {
        Self(dreamvm_bif_traits::NifCallTermDocument::Atom(atom))
    }
}

impl Encode for SelectedSemanticTermDocument {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        encode_nif_call_term(&self.0, context)
    }
}

/// Exact selected owner retained while a semantic document is built.
#[must_use = "a semantic-document source must be consumed or explicitly retired"]
#[doc(hidden)]
pub struct SelectedSemanticTermDocumentSource {
    source: Option<OwnedTerm>,
}

impl std::fmt::Debug for SelectedSemanticTermDocumentSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedSemanticTermDocumentSource")
            .finish_non_exhaustive()
    }
}

impl SelectedSemanticTermDocumentSource {
    /// Wrap one exact owner without projecting or inspecting it.
    pub fn from_owned(source: OwnedTerm) -> Self {
        Self {
            source: Some(source),
        }
    }

    /// Recover the exact retained owner.
    pub fn into_owned(mut self) -> OwnedTerm {
        self.take_source()
    }

    fn take_source(&mut self) -> OwnedTerm {
        self.source
            .take()
            .expect("semantic-document source consumed once")
    }

    /// Retire the exact retained owner while containing destructor incidents.
    ///
    /// # Errors
    ///
    /// Returns an incident marker when destroying the owner panics. The panic
    /// and its payload remain contained.
    pub fn retire(mut self) -> Result<(), SelectedSemanticTermDocumentRetirementIncident> {
        let source = self.take_source();
        match catch_unwind(AssertUnwindSafe(|| drop(source))) {
            Ok(()) => Ok(()),
            Err(incident) => {
                contain_selected_encode_panic(incident);
                Err(SelectedSemanticTermDocumentRetirementIncident)
            }
        }
    }
}

impl Drop for SelectedSemanticTermDocumentSource {
    fn drop(&mut self) {
        if let Some(source) = self.source.take()
            && let Err(incident) = catch_unwind(AssertUnwindSafe(|| drop(source)))
        {
            contain_selected_encode_panic(incident);
        }
    }
}

/// A contained owner-destructor incident during semantic-document retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedSemanticTermDocumentRetirementIncident;

/// Structural failure while constructing a source-free semantic document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSemanticTermDocumentStructureRejection {
    /// More than one root was observed.
    MultipleRoots,
    /// Container boundaries were unbalanced.
    Unbalanced,
    /// A container emitted the wrong number of children.
    ChildArity,
    /// Binary chunks exceeded the declared significant-bit length.
    BinaryLength,
    /// Semantic output storage was unavailable.
    Storage,
}

/// Why a bounded selected semantic-document session terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSemanticTermDocumentRejection {
    /// The fixed total semantic-work bound was exhausted.
    WorkLimit,
    /// The lower cursor rejected an empty work slice.
    EmptyWorkBudget,
    /// The semantic event stream was structurally invalid.
    Document(SelectedSemanticTermDocumentStructureRejection),
    /// Host-only traversal storage was unavailable.
    Storage,
    /// The immutable source failed its sealed projection contract.
    Projection,
    /// A resource cannot enter this source-free document.
    Resource,
    /// An internal-only term family reached this boundary.
    PrivateTerm,
    /// A magic-reference recovery association could not be preserved.
    MagicReference,
    /// A completed or rejected lower session was resumed.
    Terminal,
}

/// Capacity required before a semantic-document session can continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSemanticTermDocumentCapacityRequest {
    /// The source cursor needs this total traversal-stack capacity.
    CursorWork(usize),
    /// Host-only semantic storage must reserve for the next fixed slice.
    DocumentWork(usize),
}

/// Why explicit cursor-capacity growth was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSemanticTermDocumentCapacityRejection {
    /// Requested capacity was below the live traversal stack length.
    CapacityShrink,
    /// Host allocation failed.
    Storage,
    /// The lower cursor was already terminal.
    Terminal,
}

/// Failed cursor-capacity preparation retaining the exact session.
#[must_use = "capacity failure retains the semantic-document session"]
#[doc(hidden)]
pub struct SelectedSemanticTermDocumentCapacityFailure {
    /// Exact move-only continuation.
    pub session: SelectedSemanticTermDocumentSession,
    /// Typed capacity rejection.
    pub rejection: SelectedSemanticTermDocumentCapacityRejection,
}

/// Move-only bounded projection of one owned term into a source-free document.
#[must_use = "a semantic-document session must resume, finish, or recover its source"]
#[doc(hidden)]
pub struct SelectedSemanticTermDocumentSession {
    session: Option<dreamvm_bif_traits::NifLoadTermDocumentSession>,
    work_remaining: usize,
}

impl std::fmt::Debug for SelectedSemanticTermDocumentSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedSemanticTermDocumentSession")
            .field("work_remaining", &self.work_remaining)
            .finish_non_exhaustive()
    }
}

impl SelectedSemanticTermDocumentSession {
    /// Retain one exact owned source without inspecting it.
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            session: Some(dreamvm_bif_traits::NifLoadTermDocumentSession::new(source)),
            work_remaining: SELECTED_SEMANTIC_TERM_DOCUMENT_MAX_WORK,
        }
    }

    fn from_session(
        session: dreamvm_bif_traits::NifLoadTermDocumentSession,
        work_remaining: usize,
    ) -> Self {
        Self {
            session: Some(session),
            work_remaining,
        }
    }

    /// Recover the exact source retained by this session.
    pub fn into_source(mut self) -> SelectedSemanticTermDocumentSource {
        let source = self.take_session().into_source();
        SelectedSemanticTermDocumentSource::from_owned(source)
    }

    fn take_session(&mut self) -> dreamvm_bif_traits::NifLoadTermDocumentSession {
        self.session
            .take()
            .expect("semantic-document session consumed once")
    }

    /// Grow the opaque traversal stack between bounded source reads.
    ///
    /// # Errors
    ///
    /// Returns the exact session with a typed rejection when the requested
    /// capacity cannot be reserved or the lower cursor is terminal.
    #[allow(clippy::result_large_err)] // boxing would make exact recovery itself fallible
    pub fn reserve_cursor_capacity(
        mut self,
        required: usize,
    ) -> Result<Self, SelectedSemanticTermDocumentCapacityFailure> {
        let session = self.take_session();
        match session.reserve_cursor_capacity(required) {
            Ok(session) => {
                self.session = Some(session);
                Ok(self)
            }
            Err(failure) => Err(SelectedSemanticTermDocumentCapacityFailure {
                session: Self::from_session(failure.session, self.work_remaining),
                rejection: map_semantic_document_capacity_rejection(failure.rejection),
            }),
        }
    }

    /// Attempt to advance by one fixed positive semantic-work slice.
    ///
    /// Capacity requests and an already exhausted total-work bound can return
    /// without charging source work.
    pub fn resume(mut self) -> SelectedSemanticTermDocumentProgress {
        let session = self.take_session();
        if self.work_remaining == 0 {
            return SelectedSemanticTermDocumentProgress::Failed {
                source: SelectedSemanticTermDocumentSource::from_owned(session.into_source()),
                rejection: SelectedSemanticTermDocumentRejection::WorkLimit,
                work_charged: 0,
            };
        }
        let budget = self
            .work_remaining
            .min(SELECTED_SEMANTIC_TERM_DOCUMENT_SLICE_WORK);
        match session.resume(budget) {
            dreamvm_bif_traits::NifLoadTermDocumentProgress::Pending {
                session,
                work_charged,
            } => SelectedSemanticTermDocumentProgress::Pending {
                session: Self::from_session(
                    session,
                    self.work_remaining.saturating_sub(work_charged),
                ),
                work_charged,
            },
            dreamvm_bif_traits::NifLoadTermDocumentProgress::NeedCapacity {
                session,
                request,
                work_charged,
            } => SelectedSemanticTermDocumentProgress::NeedCapacity {
                session: Self::from_session(
                    session,
                    self.work_remaining.saturating_sub(work_charged),
                ),
                request: map_semantic_document_capacity_request(request),
                work_charged,
            },
            dreamvm_bif_traits::NifLoadTermDocumentProgress::Ready {
                source,
                document,
                work_charged,
            } => SelectedSemanticTermDocumentProgress::Ready {
                source: SelectedSemanticTermDocumentSource::from_owned(source),
                document: SelectedSemanticTermDocument::from_projected(document),
                work_charged,
            },
            dreamvm_bif_traits::NifLoadTermDocumentProgress::Failed {
                source,
                rejection,
                work_charged,
            } => SelectedSemanticTermDocumentProgress::Failed {
                source: SelectedSemanticTermDocumentSource::from_owned(source),
                rejection: map_semantic_document_rejection(rejection),
                work_charged,
            },
        }
    }
}

impl Drop for SelectedSemanticTermDocumentSession {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            drop(SelectedSemanticTermDocumentSource::from_owned(
                session.into_source(),
            ));
        }
    }
}

/// Progress from one bounded semantic-document slice.
#[must_use = "semantic-document progress must be resumed or settled"]
#[doc(hidden)]
pub enum SelectedSemanticTermDocumentProgress {
    /// More source projection work remains.
    Pending {
        /// Exact move-only continuation.
        session: SelectedSemanticTermDocumentSession,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Host-only traversal or semantic storage must grow before retry.
    NeedCapacity {
        /// Exact move-only continuation.
        session: SelectedSemanticTermDocumentSession,
        /// Exact capacity request.
        request: SelectedSemanticTermDocumentCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// The source-free semantic document is complete.
    Ready {
        /// Exact retained source.
        source: SelectedSemanticTermDocumentSource,
        /// Canonical source-free semantic value.
        document: SelectedSemanticTermDocument,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Projection or construction failed.
    Failed {
        /// Exact retained source.
        source: SelectedSemanticTermDocumentSource,
        /// Typed rejection.
        rejection: SelectedSemanticTermDocumentRejection,
        /// Work charged before rejection.
        work_charged: usize,
    },
}

fn map_semantic_document_capacity_request(
    request: dreamvm_bif_traits::NifLoadTermDocumentCapacityRequest,
) -> SelectedSemanticTermDocumentCapacityRequest {
    match request {
        dreamvm_bif_traits::NifLoadTermDocumentCapacityRequest::CursorWork(required) => {
            SelectedSemanticTermDocumentCapacityRequest::CursorWork(required)
        }
        dreamvm_bif_traits::NifLoadTermDocumentCapacityRequest::DocumentWork(required) => {
            SelectedSemanticTermDocumentCapacityRequest::DocumentWork(required)
        }
    }
}

fn map_semantic_document_capacity_rejection(
    rejection: OwnedTermVisitCursorCapacityRejection,
) -> SelectedSemanticTermDocumentCapacityRejection {
    match rejection {
        OwnedTermVisitCursorCapacityRejection::CapacityShrink => {
            SelectedSemanticTermDocumentCapacityRejection::CapacityShrink
        }
        OwnedTermVisitCursorCapacityRejection::Storage => {
            SelectedSemanticTermDocumentCapacityRejection::Storage
        }
        OwnedTermVisitCursorCapacityRejection::Terminal => {
            SelectedSemanticTermDocumentCapacityRejection::Terminal
        }
    }
}

fn map_semantic_document_rejection(
    rejection: dreamvm_bif_traits::NifLoadTermDocumentSessionRejection,
) -> SelectedSemanticTermDocumentRejection {
    use dreamvm_bif_traits::NifLoadTermDocumentSessionRejection as Lower;
    match rejection {
        Lower::EmptyWorkBudget => SelectedSemanticTermDocumentRejection::EmptyWorkBudget,
        Lower::Document(rejection) => {
            SelectedSemanticTermDocumentRejection::Document(match rejection {
                dreamvm_bif_traits::NifLoadTermDocumentRejection::Resource => {
                    return SelectedSemanticTermDocumentRejection::Resource;
                }
                dreamvm_bif_traits::NifLoadTermDocumentRejection::MultipleRoots => {
                    SelectedSemanticTermDocumentStructureRejection::MultipleRoots
                }
                dreamvm_bif_traits::NifLoadTermDocumentRejection::Unbalanced => {
                    SelectedSemanticTermDocumentStructureRejection::Unbalanced
                }
                dreamvm_bif_traits::NifLoadTermDocumentRejection::ChildArity => {
                    SelectedSemanticTermDocumentStructureRejection::ChildArity
                }
                dreamvm_bif_traits::NifLoadTermDocumentRejection::BinaryLength => {
                    SelectedSemanticTermDocumentStructureRejection::BinaryLength
                }
                dreamvm_bif_traits::NifLoadTermDocumentRejection::Storage => {
                    SelectedSemanticTermDocumentStructureRejection::Storage
                }
            })
        }
        Lower::Storage => SelectedSemanticTermDocumentRejection::Storage,
        Lower::Projection => SelectedSemanticTermDocumentRejection::Projection,
        Lower::Resource => SelectedSemanticTermDocumentRejection::Resource,
        Lower::PrivateTerm => SelectedSemanticTermDocumentRejection::PrivateTerm,
        Lower::MagicReference => SelectedSemanticTermDocumentRejection::MagicReference,
        Lower::Terminal => SelectedSemanticTermDocumentRejection::Terminal,
    }
}

/// One move-only destination-owned selected encoding.
#[must_use = "a selected encoding must enter the scheduler send transaction or be retired"]
pub struct SelectedEncodeRecipe {
    owned_roles: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
}

/// Inert custody of one exact destination-neutral selected encoding.
/// Owned roles and the original plan move intact; this grants no term scope.
#[doc(hidden)]
pub struct SelectedEncodeRecipeTransfer {
    owned_roles: Vec<OwnedTerm>,
    plan: dreamvm_term::PreparedTermBuildPlanTransfer,
}
impl SelectedEncodeRecipe {
    /// Move original recipe custody without constructing another owned term.
    #[doc(hidden)]
    pub fn into_transfer(self) -> SelectedEncodeRecipeTransfer {
        let Self { owned_roles, plan } = self;
        SelectedEncodeRecipeTransfer {
            owned_roles,
            plan: plan.into_transfer(),
        }
    }
}
impl SelectedEncodeRecipeTransfer {
    /// Rejoin the original recipe for its canonical destination build consumer.
    #[doc(hidden)]
    pub fn restore(self) -> SelectedEncodeRecipe {
        let Self { owned_roles, plan } = self;
        SelectedEncodeRecipe {
            owned_roles,
            plan: plan.restore(),
        }
    }
}
/// Preadmitted empty conversion storage for an original recipe cohort.
#[doc(hidden)]
pub struct SelectedEncodeRecipeCohortForward(Vec<SelectedEncodeRecipeTransfer>);
/// Inert exact recipe cohort, preserving its order and original cold capacity.
#[doc(hidden)]
pub struct SelectedEncodeRecipeCohortTransfer(Vec<SelectedEncodeRecipeTransfer>);
/// Original empty recipe vector retained locally for allocation-free rollback.
#[doc(hidden)]
pub struct SelectedEncodeRecipeCohortInverse(Vec<SelectedEncodeRecipe>);
impl SelectedEncodeRecipeCohortForward {
    /// Admit conversion storage while every original recipe remains in place.
    ///
    /// # Errors
    /// Returns capacity refusal without consuming any recipe or owned role.
    #[doc(hidden)]
    pub fn prepare(
        original: &Vec<SelectedEncodeRecipe>,
    ) -> Result<Self, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(original.capacity())?;
        Ok(Self(values))
    }
    /// Move original recipes and retain the same empty source allocation.
    #[doc(hidden)]
    pub fn withdraw(
        self,
        mut original: Vec<SelectedEncodeRecipe>,
    ) -> (
        SelectedEncodeRecipeCohortTransfer,
        SelectedEncodeRecipeCohortInverse,
    ) {
        let Self(mut values) = self;
        assert!(values.is_empty() && values.capacity() >= original.len());
        for recipe in original.drain(..) {
            values.push(recipe.into_transfer());
        }
        (
            SelectedEncodeRecipeCohortTransfer(values),
            SelectedEncodeRecipeCohortInverse(original),
        )
    }
}
impl SelectedEncodeRecipeCohortTransfer {
    /// Admit empty destination storage before complete owner installation.
    ///
    /// # Errors
    /// Returns capacity refusal with the complete flight unchanged.
    #[doc(hidden)]
    pub fn prepare_restore(
        &self,
    ) -> Result<SelectedEncodeRecipeCohortInverse, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(self.0.capacity())?;
        Ok(SelectedEncodeRecipeCohortInverse(values))
    }
    /// Restore exact original recipe order into preadmitted or original storage.
    #[doc(hidden)]
    pub fn restore(self, storage: SelectedEncodeRecipeCohortInverse) -> Vec<SelectedEncodeRecipe> {
        let SelectedEncodeRecipeCohortInverse(mut values) = storage;
        assert!(values.is_empty() && values.capacity() >= self.0.len());
        for recipe in self.0 {
            values.push(recipe.restore());
        }
        values
    }
}

/// One Send-safe typed source for a selected off-thread encoding.
///
/// [`PreparedTermBuildPlan`] is deliberately scheduler-thread-bound. Public
/// async and blocking import wrappers therefore move their Rust values through
/// this purpose-specific carrier and seal the ordinary
/// [`SelectedEncodeRecipe`] only after the destination scheduler admits the
/// request. The source remains exact through any encoding rejection.
#[must_use = "a selected encoding source must enter the scheduler or be retired"]
pub struct SelectedEncodeSource {
    source: Box<dyn SelectedEncodeSourceValue>,
}

trait SelectedEncodeSourceValue: Send {
    fn prepare(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeBorrowFailure>;

    fn seal(
        self: Box<Self>,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure>;
}

struct TypedSelectedEncodeSource<T>(T);

impl<T> SelectedEncodeSourceValue for TypedSelectedEncodeSource<T>
where
    T: Encode + Send + 'static,
{
    fn prepare(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeBorrowFailure> {
        SelectedEncodeRecipe::try_from_borrowed_in(&self.0, identity_domain)
    }

    fn seal(
        self: Box<Self>,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure> {
        let source = self.0;
        match SelectedEncodeRecipe::try_from_borrowed_in_optional_domain(&source, identity_domain) {
            Ok(recipe) => {
                drop(source);
                Ok(recipe)
            }
            Err(failure) => Err(SelectedEncodeSourceFailure {
                source: Box::new(source),
                failure,
            }),
        }
    }
}

impl std::fmt::Debug for SelectedEncodeSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeSource")
            .finish_non_exhaustive()
    }
}

impl SelectedEncodeSource {
    /// Retain one typed Rust value for encoding by its destination scheduler.
    pub fn from_owned<T>(source: T) -> Self
    where
        T: Encode + Send + 'static,
    {
        Self {
            source: Box::new(TypedSelectedEncodeSource(source)),
        }
    }

    /// Prepare a receiving-VM recipe while retaining the original Rust source.
    ///
    /// The same-pid argument consumer uses this borrowed seam to catch encoding
    /// and retire the source independently from formed recipe owners, outside
    /// resident loans. The caller must handle arbitrary encoder panics and
    /// retire both owners on rejection. Foreign local identities become
    /// external values, as with [`Self::seal_in`].
    #[doc(hidden)]
    pub fn prepare_in(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeBorrowFailure> {
        self.source.prepare(identity_domain)
    }

    /// Seal this source into the scheduler-local semantic build recipe.
    #[doc(hidden)]
    pub fn seal(self) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure> {
        self.source.seal(None)
    }

    /// Seal a typed source for its receiving VM.
    /// Foreign local identities become external values without transferring authority.
    #[doc(hidden)]
    pub fn seal_in(
        self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure> {
        self.source.seal(Some(identity_domain))
    }
}

/// A rejected off-thread encoding retaining the exact typed Rust source and
/// every canonical role formed before rejection.
#[must_use = "the typed source and formed roles must be retired"]
pub struct SelectedEncodeSourceFailure {
    source: Box<dyn std::any::Any + Send>,
    failure: SelectedEncodeBorrowFailure,
}

impl std::fmt::Debug for SelectedEncodeSourceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeSourceFailure")
            .field("source_type", &self.source.as_ref().type_id())
            .finish()
    }
}

impl SelectedEncodeSourceFailure {
    /// Recover the exact typed source and every role formed by the rejected
    /// scheduler-local seal.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Box<dyn std::any::Any + Send>, SelectedEncodeBorrowFailure) {
        (self.source, self.failure)
    }
}

impl std::fmt::Debug for SelectedEncodeRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeRecipe")
            .field("owned_role_count", &self.owned_roles.len())
            .finish_non_exhaustive()
    }
}

impl SelectedEncodeRecipe {
    /// Encode a borrowed Rust value without transferring its source authority.
    ///
    /// The source remains with its caller while fresh owned roles and a
    /// destination-neutral plan are prepared. An external process call can
    /// move the existing inert recipe transfer into scheduler ingress; the
    /// destination still supplies its original heap scope and complete roots.
    /// Rejection returns every shared role formed by the failed attempt.
    #[doc(hidden)]
    pub fn try_from_borrowed<T: Encode + ?Sized>(
        value: &T,
    ) -> Result<Self, SelectedEncodeBorrowFailure> {
        Self::try_from_borrowed_in_optional_domain(value, None)
    }

    /// Encode a typed value for its receiving VM, preserving owned graph scope.
    #[doc(hidden)]
    pub fn try_from_borrowed_in<T: Encode + ?Sized>(
        value: &T,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, SelectedEncodeBorrowFailure> {
        Self::try_from_borrowed_in_optional_domain(value, Some(identity_domain))
    }

    fn try_from_borrowed_in_optional_domain<T: Encode + ?Sized>(
        value: &T,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<Self, SelectedEncodeBorrowFailure> {
        let role_count = value.selected_owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(SelectedEncodeBorrowFailure::new(
                owned_roles,
                Some(SelectedEncodeRejection::Storage),
                None,
            ));
        }
        let plan = catch_unwind(AssertUnwindSafe(|| {
            Self::build_borrowed_plan(value, role_count, &mut owned_roles, identity_domain)
        }));
        match plan {
            Err(incident) => Err(SelectedEncodeBorrowFailure::new(
                owned_roles,
                None,
                Some(incident),
            )),
            Ok(plan) => match plan {
                Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
                Ok(_) => Err(SelectedEncodeBorrowFailure::new(
                    owned_roles,
                    Some(SelectedEncodeRejection::RoleArity),
                    None,
                )),
                Err(rejection) => Err(SelectedEncodeBorrowFailure::new(
                    owned_roles,
                    Some(SelectedEncodeRejection::Plan(rejection)),
                    None,
                )),
            },
        }
    }

    /// Encode an owned Rust value while retaining it exactly on failure.
    ///
    /// # Errors
    ///
    /// Returns the original value and formed roles if storage admission,
    /// declared role arity, or semantic plan construction fails.
    pub fn try_from_owned<T: Encode>(value: T) -> Result<Self, SelectedEncodeFailure<T>> {
        Self::try_from_owned_in_optional_domain(value, None)
    }

    /// Encode an owned typed value for its receiving VM.
    #[doc(hidden)]
    pub fn try_from_owned_in<T: Encode>(
        value: T,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, SelectedEncodeFailure<T>> {
        Self::try_from_owned_in_optional_domain(value, Some(identity_domain))
    }

    fn try_from_owned_in_optional_domain<T: Encode>(
        value: T,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<Self, SelectedEncodeFailure<T>> {
        let role_count = value.selected_owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::Storage,
            });
        }
        match Self::build_borrowed_plan(&value, role_count, &mut owned_roles, identity_domain) {
            Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
            Ok(_) => Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::RoleArity,
            }),
            Err(rejection) => Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::Plan(rejection),
            }),
        }
    }

    fn build_borrowed_plan<T: Encode + ?Sized>(
        value: &T,
        role_count: usize,
        owned_roles: &mut Vec<OwnedTerm>,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(role_count, |builder, roots| {
            let mut context = SelectedEncodeContext {
                builder,
                roots,
                owned_roles,
                identity_domain,
            };
            let root = value.encode_selected(&mut context)?;
            context.builder.select_result(root)
        })
    }

    /// Consume into exact owned roles and the enclosing semantic plan.
    pub fn into_parts(self) -> (Vec<OwnedTerm>, PreparedTermBuildPlan) {
        (self.owned_roles, self.plan)
    }
}

/// Why a selected recipe could not be sealed.
#[derive(Debug)]
pub enum SelectedEncodeRejection {
    /// Exact host-only role storage could not be reserved.
    Storage,
    /// An implementation's declared and observed role arities differed.
    RoleArity,
    /// The destination-neutral plan rejected.
    Plan(RegionSetTermBuildRejection),
}

/// Failed borrowed selected encoding retaining every formed shared role.
#[doc(hidden)]
#[must_use = "formed owned roles must be retried or retired"]
pub struct SelectedEncodeBorrowFailure {
    owned_roles: Option<Vec<OwnedTerm>>,
    rejection: Option<SelectedEncodeRejection>,
    incident: Option<SelectedEncodePanic>,
}

/// Panic caught while a borrowed selected encoder still owns every fresh role.
#[doc(hidden)]
pub type SelectedEncodePanic = Box<dyn Any + Send + 'static>;

impl SelectedEncodeBorrowFailure {
    fn new(
        owned_roles: Vec<OwnedTerm>,
        rejection: Option<SelectedEncodeRejection>,
        incident: Option<SelectedEncodePanic>,
    ) -> Self {
        debug_assert_eq!(rejection.is_some(), incident.is_none());
        Self {
            owned_roles: Some(owned_roles),
            rejection,
            incident,
        }
    }

    /// Recover every fresh role and the exact typed or panic rejection.
    #[doc(hidden)]
    pub fn into_parts(
        mut self,
    ) -> (
        Vec<OwnedTerm>,
        Option<SelectedEncodeRejection>,
        Option<SelectedEncodePanic>,
    ) {
        (
            self.owned_roles
                .take()
                .expect("a borrowed encode failure retains its fresh roles"),
            self.rejection.take(),
            self.incident.take(),
        )
    }
}

impl Drop for SelectedEncodeBorrowFailure {
    fn drop(&mut self) {
        if let Some(roles) = self.owned_roles.take() {
            retire_selected_encode_roles_contained(roles);
        }
        if let Some(incident) = self.incident.take() {
            contain_selected_encode_panic(incident);
        }
    }
}

fn retire_selected_encode_roles_contained(mut roles: Vec<OwnedTerm>) {
    while let Some(role) = roles.pop() {
        if let Err(incident) = catch_unwind(AssertUnwindSafe(|| drop(role))) {
            contain_selected_encode_panic(incident);
        }
    }
}

pub(crate) fn contain_selected_encode_panic(incident: SelectedEncodePanic) {
    if let Err(replacement) = catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

/// Failed selected encoding retaining its exact Rust source and shared roles.
#[must_use = "the source and retained owned roles must be recovered or retired"]
pub struct SelectedEncodeFailure<T> {
    /// Exact input value.
    pub source: T,
    /// Shared immutable roles formed before the rejection.
    pub owned_roles: Vec<OwnedTerm>,
    /// Typed rejection.
    pub rejection: SelectedEncodeRejection,
}

impl Encode for OwnedTerm {
    fn selected_owned_role_count(&self) -> usize {
        1
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.owned_role(self.clone())
    }
}

impl Encode for bool {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(Atom::known(if *self { "true" } else { "false" }))
    }
}

impl Encode for () {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.tuple(&[])
    }
}

macro_rules! impl_signed_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.signed(*self as i64)
            }
        }
    )*};
}

macro_rules! impl_unsigned_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.unsigned(*self as u64)
            }
        }
    )*};
}

impl_signed_encode!(i8, i16, i32, i64, isize);
impl_unsigned_encode!(u8, u16, u32, u64, usize);

impl Encode for i128 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for u128 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for BigInt {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(self.clone())
    }
}

impl Encode for f64 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(*self)
    }
}

impl Encode for f32 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(f64::from(*self))
    }
}

impl Encode for Atom {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(self.clone())
    }
}

impl Encode for Pid {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.pid(self.clone())
    }
}

impl Encode for Ref {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.reference(self.clone())
    }
}

impl Encode for Port {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.port(self.clone())
    }
}

/// Owned byte buffer encoded as a BEAM binary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Bytes(Vec<u8>);

impl Bytes {
    /// Copy one byte slice.
    #[must_use]
    pub fn copy_from_slice(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    /// Borrow the bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Consume the bytes.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::borrow::Borrow<[u8]> for Bytes {
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Encode for Bytes {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.0.clone())
    }
}

impl Encode for str {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.as_bytes().to_vec())
    }
}

impl Encode for String {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.as_str().encode_selected(context)
    }
}

impl<T: Encode> Encode for Option<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.as_ref().map_or(0, Encode::selected_owned_role_count)
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Some(value) => value.encode_selected(context),
            None => context.atom(Atom::known("nil")),
        }
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.iter().fold(0usize, |total, value| {
            total.saturating_add(value.selected_owned_role_count())
        })
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut tail = context.nil()?;
        for value in self.iter().rev() {
            let head = value.encode_selected(context)?;
            tail = context.cons(head, tail)?;
        }
        Ok(tail)
    }
}

impl<K: Encode, V: Encode, S> Encode for std::collections::HashMap<K, V, S> {
    fn selected_owned_role_count(&self) -> usize {
        self.iter().fold(0usize, |total, (key, value)| {
            total
                .saturating_add(key.selected_owned_role_count())
                .saturating_add(value.selected_owned_role_count())
        })
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(self.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (key, value) in self {
            let key = key.encode_selected(context)?;
            let value = value.encode_selected(context)?;
            pairs.push((key, value));
        }
        // Bound comparison admission by this actual map, without imposing a
        // semantic graph-size limit on its keys or values.
        let comparisons = self
            .len()
            .checked_mul(self.len())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        context.canonical_map(
            &pairs,
            CanonicalMapBuildBudget::new(self.len(), comparisons, usize::MAX, usize::MAX),
        )
    }
}

macro_rules! impl_tuple_encode {
    ($($name:ident),+ $(,)?) => {
        impl<$($name: Encode),+> Encode for ($($name,)+) {
            fn selected_owned_role_count(&self) -> usize {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                0usize $(.saturating_add($name.selected_owned_role_count()))+
            }

            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                let fields = [$($name.encode_selected(context)?,)+];
                context.tuple(&fields)
            }
        }
    };
}

impl_tuple_encode!(A);
impl_tuple_encode!(A, B);
impl_tuple_encode!(A, B, C);
impl_tuple_encode!(A, B, C, D);
impl_tuple_encode!(A, B, C, D, E);
impl_tuple_encode!(A, B, C, D, E, F);

/// Complete metadata for one selected fun node.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadFunHeader as SelectedFunHeader;
/// Canonical source-free semantic document built by the bounded owned walk.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocument as SelectedTermDocument;
/// One node in the canonical source-free semantic carrier.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermNodeId as SelectedNodeId;
/// Scalar or compound family in the canonical source-free carrier.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermNodeKind as SelectedNodeKind;
type SelectedNode = dreamvm_bif_traits::NifLoadTermNode;

/// Progress from one bounded typed decode workspace.
#[must_use = "typed decode progress must be resumed or settled"]
pub enum SelectedDecodeProgress<T> {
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

/// Bounded selected decoder for one owned Rust output type.
pub trait Decode: Sized {
    /// Move-only resumable decoder state.
    type State;

    /// Decode a purpose-specific owned root before source-free visitation.
    ///
    /// Most types use the semantic document below. A native resource is an
    /// exact manifest owner and cannot enter that source-free document.
    #[doc(hidden)]
    fn decode_owned_root(_source: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        None
    }

    /// Start decoding one semantic node without source access.
    ///
    /// # Errors
    ///
    /// Returns a shape mismatch if the node cannot initialize this decoder.
    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError>;

    /// Advance typed decoding under a positive work budget.
    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self>;
}

impl<T: ResourceState> Encode for Resource<T> {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.builder.resource(self.as_resource_ref())
    }
}

impl<T: ResourceState> Decode for Resource<T> {
    type State = std::convert::Infallible;

    fn decode_owned_root(source: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        let projected = source
            .as_resource_ref()
            .map_err(|_| OwnedDecodeRejection::Projection)
            .and_then(|resource| {
                let resource = resource.ok_or_else(|| {
                    OwnedDecodeRejection::Typed(ConvError::wrong_type(
                        std::any::type_name::<T>(),
                        "other",
                    ))
                })?;
                Resource::from_resource_ref(&resource).map_err(|_| {
                    OwnedDecodeRejection::Typed(ConvError::wrong_type(
                        std::any::type_name::<T>(),
                        "resource",
                    ))
                })
            });
        Some(projected)
    }

    fn begin_decode(
        _document: &SelectedTermDocument,
        _node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Err(ConvError::wrong_type(std::any::type_name::<T>(), "other"))
    }

    fn resume_decode(
        state: &mut Self::State,
        _document: &SelectedTermDocument,
        _work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        match *state {}
    }
}

/// One-shot scalar decoder state.
#[doc(hidden)]
pub struct SelectedScalarDecodeState {
    node: SelectedNodeId,
    terminal: bool,
}

fn begin_scalar(node: SelectedNodeId) -> SelectedScalarDecodeState {
    SelectedScalarDecodeState {
        node,
        terminal: false,
    }
}

macro_rules! impl_scalar_decode {
    ($ty:ty, $expected:literal, $pattern:pat => $value:expr) => {
        impl Decode for $ty {
            type State = SelectedScalarDecodeState;

            fn begin_decode(
                _document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                if work_budget == 0 || state.terminal {
                    return SelectedDecodeProgress::Pending { work_charged: 0 };
                }
                state.terminal = true;
                match document.kind(state.node) {
                    Some($pattern) => SelectedDecodeProgress::Ready {
                        value: $value,
                        work_charged: 1,
                    },
                    _ => SelectedDecodeProgress::Failed {
                        error: ConvError::wrong_type($expected, document.kind_name(state.node)),
                        work_charged: 1,
                    },
                }
            }
        }
    };
}

impl_scalar_decode!(Atom, "atom", SelectedNodeKind::Atom(value) => value.clone());
impl_scalar_decode!((), "empty tuple", SelectedNodeKind::Tuple { arity: 0 } => ());
impl_scalar_decode!(Pid, "pid", SelectedNodeKind::Pid(value) => value.clone());
impl_scalar_decode!(Port, "port", SelectedNodeKind::Port(value) => value.clone());
impl_scalar_decode!(Ref, "reference", SelectedNodeKind::Reference(value) => value.clone());
impl_scalar_decode!(f64, "float", SelectedNodeKind::Float(value) => f64::from_bits(*value));
impl_scalar_decode!(f32, "float", SelectedNodeKind::Float(value) => f64::from_bits(*value) as f32);

impl Decode for bool {
    type State = SelectedScalarDecodeState;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(begin_scalar(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 || state.terminal {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        state.terminal = true;
        match document.kind(state.node) {
            Some(SelectedNodeKind::Atom(atom)) if atom.as_str() == "true" => {
                SelectedDecodeProgress::Ready {
                    value: true,
                    work_charged: 1,
                }
            }
            Some(SelectedNodeKind::Atom(atom)) if atom.as_str() == "false" => {
                SelectedDecodeProgress::Ready {
                    value: false,
                    work_charged: 1,
                }
            }
            _ => SelectedDecodeProgress::Failed {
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
    state: &mut SelectedScalarDecodeState,
    document: &SelectedTermDocument,
    work_budget: usize,
    expected: &'static str,
) -> SelectedDecodeProgress<T>
where
    T: TryFrom<i128>,
{
    if work_budget == 0 || state.terminal {
        return SelectedDecodeProgress::Pending { work_charged: 0 };
    }
    state.terminal = true;
    let value = match document.kind(state.node) {
        Some(SelectedNodeKind::Small(value)) => i128::from(*value),
        Some(SelectedNodeKind::BigInt { sign, limbs }) => {
            let Some([limb]) = document.limbs(*limbs) else {
                return SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type(expected, "integer outside target range"),
                    work_charged: 1,
                };
            };
            let magnitude = i128::from(*limb);
            if matches!(sign, dreamvm_bif_traits::NifLoadBigIntSign::Negative) {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => {
            return SelectedDecodeProgress::Failed {
                error: ConvError::wrong_type(expected, document.kind_name(state.node)),
                work_charged: 1,
            };
        }
    };
    match T::try_from(value) {
        Ok(value) => SelectedDecodeProgress::Ready {
            value,
            work_charged: 1,
        },
        Err(_) => SelectedDecodeProgress::Failed {
            error: ConvError::wrong_type(expected, "integer outside target range"),
            work_charged: 1,
        },
    }
}

macro_rules! impl_signed_decode {
    ($($ty:ty),* $(,)?) => {$(
        impl Decode for $ty {
            type State = SelectedScalarDecodeState;

            fn begin_decode(
                _document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                decode_machine_integer(state, document, work_budget, stringify!($ty))
            }
        }
    )*};
}

impl_signed_decode!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

/// Bounded binary decoder state used by `Bytes` and `String`.
#[doc(hidden)]
pub struct SelectedBytesDecodeState {
    node: SelectedNodeId,
    offset: usize,
    bytes: Vec<u8>,
}

impl Decode for Bytes {
    type State = SelectedBytesDecodeState;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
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
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        let Some((source, _)) = document.binary_parts(state.node) else {
            return SelectedDecodeProgress::Failed {
                error: ConvError::wrong_type("binary", "invalid binary range"),
                work_charged: 0,
            };
        };
        let remaining = source.len().saturating_sub(state.offset);
        let chunks = remaining.div_ceil(8).min(work_budget);
        let copy_len = remaining.min(chunks.saturating_mul(8));
        if state.bytes.try_reserve(copy_len).is_err() {
            return SelectedDecodeProgress::NeedCapacity {
                work_charged: 0,
                additional: copy_len,
            };
        }
        state
            .bytes
            .extend_from_slice(&source[state.offset..state.offset + copy_len]);
        state.offset += copy_len;
        if state.offset == source.len() {
            SelectedDecodeProgress::Ready {
                value: Bytes(std::mem::take(&mut state.bytes)),
                work_charged: chunks.max(1),
            }
        } else {
            SelectedDecodeProgress::Pending {
                work_charged: chunks,
            }
        }
    }
}

/// Bounded UTF-8 string decoder state.
#[doc(hidden)]
pub struct SelectedStringDecodeState(SelectedBytesDecodeState);

impl Decode for String {
    type State = SelectedStringDecodeState;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Bytes::begin_decode(document, node).map(SelectedStringDecodeState)
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        match Bytes::resume_decode(&mut state.0, document, work_budget) {
            SelectedDecodeProgress::Pending { work_charged } => {
                SelectedDecodeProgress::Pending { work_charged }
            }
            SelectedDecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => SelectedDecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            SelectedDecodeProgress::Ready {
                value,
                work_charged,
            } => match String::from_utf8(value.into_vec()) {
                Ok(value) => SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                },
                Err(_) => SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("UTF-8 binary", "non-UTF-8 binary"),
                    work_charged,
                },
            },
            SelectedDecodeProgress::Failed {
                error,
                work_charged,
            } => SelectedDecodeProgress::Failed {
                error,
                work_charged,
            },
        }
    }
}

/// Bounded optional-value decoder state.
#[doc(hidden)]
pub enum SelectedOptionDecodeState<T: Decode> {
    /// The shape has not been inspected yet.
    Start(SelectedNodeId),
    /// A non-nil value is being decoded.
    Some(T::State),
    /// The value was already returned.
    Terminal,
}

impl<T: Decode> Decode for Option<T> {
    type State = SelectedOptionDecodeState<T>;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(SelectedOptionDecodeState::Start(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        if let SelectedOptionDecodeState::Start(node) = state {
            if matches!(document.kind(*node), Some(SelectedNodeKind::Atom(value)) if value.as_str() == "nil")
            {
                *state = SelectedOptionDecodeState::Terminal;
                return SelectedDecodeProgress::Ready {
                    value: None,
                    work_charged: 1,
                };
            }
            let child = match T::begin_decode(document, *node) {
                Ok(child) => child,
                Err(error) => {
                    *state = SelectedOptionDecodeState::Terminal;
                    return SelectedDecodeProgress::Failed {
                        error,
                        work_charged: 1,
                    };
                }
            };
            *state = SelectedOptionDecodeState::Some(child);
        }
        match state {
            SelectedOptionDecodeState::Some(child) => {
                match T::resume_decode(child, document, work_budget) {
                    SelectedDecodeProgress::Ready {
                        value,
                        work_charged,
                    } => {
                        *state = SelectedOptionDecodeState::Terminal;
                        SelectedDecodeProgress::Ready {
                            value: Some(value),
                            work_charged,
                        }
                    }
                    SelectedDecodeProgress::Pending { work_charged } => {
                        SelectedDecodeProgress::Pending { work_charged }
                    }
                    SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    },
                    SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        *state = SelectedOptionDecodeState::Terminal;
                        SelectedDecodeProgress::Failed {
                            error,
                            work_charged,
                        }
                    }
                }
            }
            SelectedOptionDecodeState::Start(_) | SelectedOptionDecodeState::Terminal => {
                SelectedDecodeProgress::Pending { work_charged: 0 }
            }
        }
    }
}

/// Bounded proper-list decoder state.
#[doc(hidden)]
pub struct SelectedVecDecodeState<T: Decode> {
    cursor: SelectedNodeId,
    head_state: Option<T::State>,
    values: Vec<T>,
    terminal: bool,
}

impl<T: Decode> Decode for Vec<T> {
    type State = SelectedVecDecodeState<T>;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(SelectedVecDecodeState {
            cursor: node,
            head_state: None,
            values: Vec::new(),
            terminal: false,
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        let mut work_charged = 0usize;
        while work_charged < work_budget && !state.terminal {
            match document.kind(state.cursor) {
                Some(SelectedNodeKind::Nil) => {
                    state.terminal = true;
                    work_charged += 1;
                    return SelectedDecodeProgress::Ready {
                        value: std::mem::take(&mut state.values),
                        work_charged,
                    };
                }
                Some(SelectedNodeKind::Cons) => {}
                _ => {
                    state.terminal = true;
                    return SelectedDecodeProgress::Failed {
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
                return SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing head"),
                    work_charged,
                };
            };
            let Some(tail) = document.child_at(state.cursor, 1) else {
                state.terminal = true;
                return SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing tail"),
                    work_charged,
                };
            };
            if state.head_state.is_none() {
                if state.values.try_reserve(1).is_err() {
                    return SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional: 1,
                    };
                }
                match T::begin_decode(document, head) {
                    Ok(child) => state.head_state = Some(child),
                    Err(error) => {
                        state.terminal = true;
                        return SelectedDecodeProgress::Failed {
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
                SelectedDecodeProgress::Pending {
                    work_charged: child,
                } => {
                    work_charged += child;
                    return SelectedDecodeProgress::Pending { work_charged };
                }
                SelectedDecodeProgress::NeedCapacity {
                    work_charged: child,
                    additional,
                } => {
                    work_charged += child;
                    return SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    };
                }
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged: child,
                } => {
                    work_charged += child;
                    state.values.push(value);
                    state.head_state = None;
                    state.cursor = tail;
                }
                SelectedDecodeProgress::Failed {
                    error,
                    work_charged: child,
                } => {
                    state.terminal = true;
                    return SelectedDecodeProgress::Failed {
                        error,
                        work_charged: work_charged + child,
                    };
                }
            }
        }
        SelectedDecodeProgress::Pending { work_charged }
    }
}

/// Bounded generic map decoder state over one retained semantic document.
#[doc(hidden)]
pub struct SelectedHashMapDecodeState<K: Decode, V: Decode, S> {
    cursor: Option<SelectedNodeId>,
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
    type State = SelectedHashMapDecodeState<K, V, S>;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        let remaining = document
            .map_pair_count(node)
            .ok_or_else(|| ConvError::wrong_type("map", document.kind_name(node)))?;
        Ok(SelectedHashMapDecodeState {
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
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        let mut work_charged = 0;
        while work_charged < work_budget && state.values.is_some() {
            if state.remaining == 0 {
                if state.cursor.is_some() {
                    return SelectedDecodeProgress::Failed {
                        error: ConvError::wrong_type("complete map", "extra child"),
                        work_charged: work_charged + 1,
                    };
                }
                return SelectedDecodeProgress::Ready {
                    value: state.values.take().expect("active map decoder"),
                    work_charged: work_charged + 1,
                };
            }
            let Some(cursor) = state.cursor else {
                return SelectedDecodeProgress::Failed {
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
                        return SelectedDecodeProgress::NeedCapacity {
                            work_charged,
                            additional: 1,
                        };
                    }
                    state.key_state = match K::begin_decode(document, cursor) {
                        Ok(child) => Some(child),
                        Err(error) => {
                            return SelectedDecodeProgress::Failed {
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
                    SelectedDecodeProgress::Ready {
                        value,
                        work_charged: child,
                    } => {
                        state.key = Some(value);
                        state.key_state = None;
                        work_charged += child;
                    }
                    SelectedDecodeProgress::Pending {
                        work_charged: child,
                    } => {
                        return SelectedDecodeProgress::Pending {
                            work_charged: work_charged + child,
                        };
                    }
                    SelectedDecodeProgress::NeedCapacity {
                        work_charged: child,
                        additional,
                    } => {
                        return SelectedDecodeProgress::NeedCapacity {
                            work_charged: work_charged + child,
                            additional,
                        };
                    }
                    SelectedDecodeProgress::Failed {
                        error,
                        work_charged: child,
                    } => {
                        return SelectedDecodeProgress::Failed {
                            error,
                            work_charged: work_charged + child,
                        };
                    }
                }
                continue;
            }
            if state.value_state.is_none() {
                let Some(value_node) = document.next_sibling(cursor) else {
                    return SelectedDecodeProgress::Failed {
                        error: ConvError::wrong_type("complete map", "missing value"),
                        work_charged: work_charged + 1,
                    };
                };
                state.value_state = match V::begin_decode(document, value_node) {
                    Ok(child) => Some(child),
                    Err(error) => {
                        return SelectedDecodeProgress::Failed {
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
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged: child,
                } => {
                    state.value = Some(value);
                    state.value_state = None;
                    work_charged += child;
                }
                SelectedDecodeProgress::Pending {
                    work_charged: child,
                } => {
                    return SelectedDecodeProgress::Pending {
                        work_charged: work_charged + child,
                    };
                }
                SelectedDecodeProgress::NeedCapacity {
                    work_charged: child,
                    additional,
                } => {
                    return SelectedDecodeProgress::NeedCapacity {
                        work_charged: work_charged + child,
                        additional,
                    };
                }
                SelectedDecodeProgress::Failed {
                    error,
                    work_charged: child,
                } => {
                    return SelectedDecodeProgress::Failed {
                        error,
                        work_charged: work_charged + child,
                    };
                }
            }
        }
        SelectedDecodeProgress::Pending { work_charged }
    }
}

macro_rules! impl_tuple_decode {
    ($state:ident; $(($ty:ident, $index:tt)),+ $(,)?) => {
        /// Bounded tuple decoder state.
        #[doc(hidden)]
        pub struct $state<$($ty: Decode),+> {
            nodes: [SelectedNodeId; impl_tuple_decode!(@count $($ty),+)],
            phase: usize,
            states: ($(Option<$ty::State>,)+),
            values: ($(Option<$ty>,)+),
        }

        impl<$($ty: Decode),+> Decode for ($($ty,)+) {
            type State = $state<$($ty),+>;

            fn begin_decode(
                document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                const ARITY: usize = impl_tuple_decode!(@count $($ty),+);
                let Some(SelectedNodeKind::Tuple { arity: ARITY }) = document.kind(node) else {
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
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                let mut work_charged = 0usize;
                while work_charged < work_budget {
                    $(
                        if state.phase == $index {
                            if state.states.$index.is_none() {
                                match $ty::begin_decode(document, state.nodes[$index]) {
                                    Ok(child) => state.states.$index = Some(child),
                                    Err(error) => return SelectedDecodeProgress::Failed {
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
                                SelectedDecodeProgress::Pending { work_charged: child } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::Pending { work_charged };
                                }
                                SelectedDecodeProgress::NeedCapacity {
                                    work_charged: child,
                                    additional,
                                } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::NeedCapacity {
                                        work_charged,
                                        additional,
                                    };
                                }
                                SelectedDecodeProgress::Ready {
                                    value,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    state.values.$index = Some(value);
                                    state.states.$index = None;
                                    state.phase += 1;
                                }
                                SelectedDecodeProgress::Failed {
                                    error,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::Failed {
                                        error,
                                        work_charged,
                                    };
                                }
                            }
                        }
                    )+
                    if state.phase == impl_tuple_decode!(@count $($ty),+) {
                        return SelectedDecodeProgress::Ready {
                            value: ($(state.values.$index.take().expect("decoded tuple field"),)+),
                            work_charged,
                        };
                    }
                }
                SelectedDecodeProgress::Pending { work_charged }
            }
        }
    };
    (@count $head:ident $(,$tail:ident)*) => {
        1usize $(+ { let _ = stringify!($tail); 1usize })*
    };
}

impl_tuple_decode!(SelectedTupleDecodeState1; (A, 0));
impl_tuple_decode!(SelectedTupleDecodeState2; (A, 0), (B, 1));
impl_tuple_decode!(SelectedTupleDecodeState3; (A, 0), (B, 1), (C, 2));
impl_tuple_decode!(SelectedTupleDecodeState4; (A, 0), (B, 1), (C, 2), (D, 3));
impl_tuple_decode!(SelectedTupleDecodeState5; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
impl_tuple_decode!(SelectedTupleDecodeState6; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
impl_tuple_decode!(SelectedTupleDecodeState7; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));

#[derive(Debug)]
enum OpenFrameKind {
    Compound {
        expected_children: usize,
    },
    BigInt {
        expected_limbs: usize,
    },
    Binary {
        bit_len: u64,
    },
    NativeRecord {
        expected_field_names: usize,
        expected_children: usize,
    },
}

#[derive(Debug)]
struct OpenFrame {
    node: SelectedNodeId,
    kind: OpenFrameKind,
    observed_children: usize,
    scalar_start: usize,
}

#[derive(Debug, Default)]
struct SelectedDocumentBuilder {
    nodes: Vec<SelectedNode>,
    frames: Vec<OpenFrame>,
    root: Option<SelectedNodeId>,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
    native_record_atom_indices: Vec<(SelectedNodeId, Vec<u32>)>,
}

/// Structural failure while consuming one bounded semantic event stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedDocumentRejection {
    /// An opaque native resource has no portable document representation.
    Resource,
    /// More than one top-level value was emitted.
    MultipleRoots,
    /// A closing event did not match the current open scalar or container.
    Unbalanced,
    /// A container emitted a different number of direct children than declared.
    ChildArity,
    /// A binary chunk exceeded the declared significant-bit length.
    BinaryLength,
    /// Exact output storage could not be reserved.
    Storage,
}

impl SelectedDocumentBuilder {
    fn reserve_for_budget(&mut self, work_budget: usize) -> Result<(), SelectedDocumentRejection> {
        let byte_budget = work_budget
            .checked_mul(8)
            .ok_or(SelectedDocumentRejection::Storage)?;
        self.nodes
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.frames
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.limbs
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.bytes
            .try_reserve(byte_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.native_field_names
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.native_record_atom_indices
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)
    }

    fn push_node(
        &mut self,
        kind: SelectedNodeKind,
    ) -> Result<SelectedNodeId, SelectedDocumentRejection> {
        let parent = self.frames.last().map(|frame| frame.node);
        let node = SelectedNodeId(self.nodes.len());
        self.nodes.push(SelectedNode {
            kind,
            parent,
            first_child: None,
            last_child: None,
            next_sibling: None,
        });
        if let Some(parent) = parent {
            let last = self.nodes[parent.0].last_child;
            if let Some(last) = last {
                self.nodes[last.0].next_sibling = Some(node);
            } else {
                self.nodes[parent.0].first_child = Some(node);
            }
            self.nodes[parent.0].last_child = Some(node);
            self.frames
                .last_mut()
                .expect("a parent node has one open frame")
                .observed_children += 1;
        } else if self.root.replace(node).is_some() {
            return Err(SelectedDocumentRejection::MultipleRoots);
        }
        Ok(node)
    }

    fn begin(
        &mut self,
        kind: SelectedNodeKind,
        frame: OpenFrameKind,
    ) -> Result<(), SelectedDocumentRejection> {
        let node = self.push_node(kind)?;
        let scalar_start = match frame {
            OpenFrameKind::BigInt { .. } => self.limbs.len(),
            OpenFrameKind::Binary { .. } => self.bytes.len(),
            OpenFrameKind::NativeRecord { .. } => self.native_field_names.len(),
            OpenFrameKind::Compound { .. } => 0,
        };
        self.frames.push(OpenFrame {
            node,
            kind: frame,
            observed_children: 0,
            scalar_start,
        });
        Ok(())
    }

    fn finish(mut self) -> Result<SelectedTermDocument, SelectedDocumentRejection> {
        if !self.frames.is_empty() {
            return Err(SelectedDocumentRejection::Unbalanced);
        }
        let root = self.root.ok_or(SelectedDocumentRejection::Unbalanced)?;
        if self.nodes.iter().any(|node| {
            node.parent
                .is_some_and(|parent| parent.0 >= self.nodes.len())
        }) {
            return Err(SelectedDocumentRejection::Unbalanced);
        }
        self.nodes.shrink_to_fit();
        self.limbs.shrink_to_fit();
        self.bytes.shrink_to_fit();
        self.native_field_names.shrink_to_fit();
        let mut document = SelectedTermDocument::from_bounded_visit(
            dreamvm_bif_traits::NifLoadTermDocumentParts {
                nodes: self.nodes,
                root,
                limbs: self.limbs,
                bytes: self.bytes,
                native_field_names: self.native_field_names,
            },
        );
        for (node, indices) in self.native_record_atom_indices {
            document
                .attach_native_record_atom_indices(node, indices)
                .map_err(|rejection| match rejection {
                    dreamvm_bif_traits::NifLoadTermDocumentRejection::Storage => {
                        SelectedDocumentRejection::Storage
                    }
                    _ => SelectedDocumentRejection::Unbalanced,
                })?;
        }
        Ok(document)
    }
}

impl OwnedTermBoundedVisitor for SelectedDocumentBuilder {
    type Error = SelectedDocumentRejection;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Resource => {
                return Err(SelectedDocumentRejection::Resource);
            }
            OwnedTermBoundedVisitEvent::Small(value) => {
                self.push_node(SelectedNodeKind::Small(value))?;
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => {
                self.push_node(SelectedNodeKind::Atom(atom))?;
            }
            OwnedTermBoundedVisitEvent::Nil => {
                self.push_node(SelectedNodeKind::Nil)?;
            }
            OwnedTermBoundedVisitEvent::Float(value) => {
                self.push_node(SelectedNodeKind::Float(value.to_bits()))?;
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                let start = self.limbs.len();
                self.begin(
                    SelectedNodeKind::BigInt {
                        sign: match sign {
                            dreamvm_term::FragmentBigIntSign::Positive => {
                                dreamvm_bif_traits::NifLoadBigIntSign::Positive
                            }
                            dreamvm_term::FragmentBigIntSign::Negative => {
                                dreamvm_bif_traits::NifLoadBigIntSign::Negative
                            }
                        },
                        limbs: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::BigInt {
                        expected_limbs: limb_count,
                    },
                )?;
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::BigInt { .. }) {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                self.limbs.push(limb);
            }
            OwnedTermBoundedVisitEvent::EndBigInt => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let OpenFrameKind::BigInt { expected_limbs } = frame.kind else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                let end = self.limbs.len();
                if end.saturating_sub(frame.scalar_start) != expected_limbs {
                    return Err(SelectedDocumentRejection::ChildArity);
                }
                let SelectedNodeKind::BigInt { limbs, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                *limbs = dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::Reference(value) => {
                self.push_node(SelectedNodeKind::Reference(value))?;
            }
            OwnedTermBoundedVisitEvent::Port(value) => {
                self.push_node(SelectedNodeKind::Port(value))?;
            }
            OwnedTermBoundedVisitEvent::Pid(value) => {
                self.push_node(SelectedNodeKind::Pid(value))?;
            }
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => {
                let start = self.bytes.len();
                self.begin(
                    SelectedNodeKind::Binary {
                        bytes: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                        bit_len,
                    },
                    OpenFrameKind::Binary { bit_len },
                )?;
            }
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::Binary { .. }) || width == 0 || width > 64 {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                let byte_count = usize::from(width).div_ceil(8);
                self.bytes
                    .extend_from_slice(&bits.to_be_bytes()[..byte_count]);
            }
            OwnedTermBoundedVisitEvent::EndBinary => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let OpenFrameKind::Binary { bit_len } = frame.kind else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                let byte_count = usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| SelectedDocumentRejection::BinaryLength)?;
                let end = self.bytes.len();
                if end.saturating_sub(frame.scalar_start) != byte_count {
                    return Err(SelectedDocumentRejection::BinaryLength);
                }
                let SelectedNodeKind::Binary { bytes, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                *bytes = dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin(
                SelectedNodeKind::Tuple { arity },
                OpenFrameKind::Compound {
                    expected_children: arity,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginCons => self.begin(
                SelectedNodeKind::Cons,
                OpenFrameKind::Compound {
                    expected_children: 2,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => self.begin(
                SelectedNodeKind::Map { pair_count },
                OpenFrameKind::Compound {
                    expected_children: pair_count
                        .checked_mul(2)
                        .ok_or(SelectedDocumentRejection::ChildArity)?,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginFun(header) => {
                let expected_children = header.env_len;
                self.begin(
                    SelectedNodeKind::Fun(SelectedFunHeader {
                        kind: match header.kind {
                            dreamvm_term::FunKind::Local => {
                                dreamvm_bif_traits::NifLoadFunKind::Local
                            }
                            dreamvm_term::FunKind::External => {
                                dreamvm_bif_traits::NifLoadFunKind::External
                            }
                        },
                        module: header.module,
                        function: header.function,
                        arity: header.arity,
                        fun_label: header.fun_label,
                        index: header.index,
                        old_index: header.old_index,
                        old_uniq: header.old_uniq,
                        new_uniq: header.new_uniq,
                        creator: header.creator,
                        env_len: header.env_len,
                    }),
                    OpenFrameKind::Compound { expected_children },
                )?;
            }
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => {
                let start = self.native_field_names.len();
                let mut indices = Vec::new();
                indices
                    .try_reserve_exact(field_count)
                    .map_err(|_| SelectedDocumentRejection::Storage)?;
                self.begin(
                    SelectedNodeKind::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::NativeRecord {
                        expected_field_names: field_count,
                        expected_children: field_count,
                    },
                )?;
                self.native_record_atom_indices.push((
                    self.frames
                        .last()
                        .ok_or(SelectedDocumentRejection::Unbalanced)?
                        .node,
                    indices,
                ));
            }
            OwnedTermBoundedVisitEvent::NativeRecordField {
                atom,
                atom_table_index,
            } => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::NativeRecord { .. }) {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                self.native_field_names.push(atom);
                let (_, indices) = self
                    .native_record_atom_indices
                    .iter_mut()
                    .rev()
                    .find(|(node, _)| *node == frame.node)
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                if indices.len() == indices.capacity() {
                    return Err(SelectedDocumentRejection::ChildArity);
                }
                indices.push(atom_table_index);
            }
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => {}
            OwnedTermBoundedVisitEvent::End => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let expected_children = match frame.kind {
                    OpenFrameKind::Compound { expected_children } => expected_children,
                    OpenFrameKind::NativeRecord {
                        expected_field_names,
                        expected_children,
                    } => {
                        let end = frame
                            .scalar_start
                            .checked_add(expected_field_names)
                            .ok_or(SelectedDocumentRejection::Storage)?;
                        if end > self.native_field_names.len() {
                            return Err(SelectedDocumentRejection::ChildArity);
                        }
                        let SelectedNodeKind::NativeRecord { field_names, .. } =
                            &mut self.nodes[frame.node.0].kind
                        else {
                            return Err(SelectedDocumentRejection::Unbalanced);
                        };
                        *field_names =
                            dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
                        expected_children
                    }
                    OpenFrameKind::BigInt { .. } | OpenFrameKind::Binary { .. } => {
                        return Err(SelectedDocumentRejection::Unbalanced);
                    }
                };
                if frame.observed_children != expected_children {
                    return Err(SelectedDocumentRejection::ChildArity);
                }
            }
        }
        Ok(())
    }
}

/// Why one bounded owned decode could not finish.
#[derive(Debug)]
pub enum OwnedDecodeRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The destination semantic document rejected the event stream.
    Document(SelectedDocumentRejection),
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
pub use dreamvm_bif_traits::NifLoadTermDocumentCapacityRequest as OwnedTermDocumentCapacityRequest;
/// Progress from the canonical bounded document session.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocumentProgress as OwnedTermDocumentProgress;
/// Canonical bounded document session shared with selected runtime settlement.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocumentSession as OwnedTermDocumentSession;

enum OwnedDecodePhase<T: Decode> {
    Visiting {
        cursor: OwnedTermVisitCursor,
        document: SelectedDocumentBuilder,
    },
    Decoding {
        source: OwnedTerm,
        document: SelectedTermDocument,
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
            phase: OwnedDecodePhase::Visiting {
                cursor: OwnedTermVisitCursor::new(source),
                document: SelectedDocumentBuilder::default(),
            },
        }
    }

    /// Recover the exact source retained by this session.
    pub fn into_source(self) -> OwnedTerm {
        match self.phase {
            OwnedDecodePhase::Visiting { cursor, .. } => cursor.into_source(),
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
            OwnedDecodePhase::Visiting {
                mut cursor,
                document,
            } => match cursor.reserve_work_capacity(required) {
                Ok(()) => Ok(Self {
                    phase: OwnedDecodePhase::Visiting { cursor, document },
                }),
                Err(rejection) => Err(OwnedDecodeCapacityFailure {
                    session: Self {
                        phase: OwnedDecodePhase::Visiting { cursor, document },
                    },
                    rejection,
                }),
            },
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
            OwnedDecodePhase::Visiting {
                mut cursor,
                mut document,
            } => {
                if let Some(decoded) = T::decode_owned_root(cursor.source()) {
                    let source = cursor.into_source();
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
                if document.reserve_for_budget(work_budget).is_err() {
                    return OwnedDecodeProgress::NeedCapacity {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting { cursor, document },
                        },
                        request: OwnedDecodeCapacityRequest::DocumentWork(work_budget),
                        work_charged: 0,
                    };
                }
                match cursor.resume(&mut document, work_budget) {
                    Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                        OwnedDecodeProgress::Pending {
                            session: Self {
                                phase: OwnedDecodePhase::Visiting { cursor, document },
                            },
                            work_charged,
                        }
                    }
                    Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => OwnedDecodeProgress::NeedCapacity {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting { cursor, document },
                        },
                        request: OwnedDecodeCapacityRequest::CursorWork(required),
                        work_charged,
                    },
                    Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                        let source = cursor.into_source();
                        let document = match document.finish() {
                            Ok(document) => document,
                            Err(rejection) => {
                                return OwnedDecodeProgress::Failed {
                                    source,
                                    rejection: OwnedDecodeRejection::Document(rejection),
                                    work_charged,
                                };
                            }
                        };
                        match T::begin_decode(&document, document.root()) {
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
                        }
                    }
                    Err(failure) => {
                        let rejection = match failure.rejection {
                            OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                                OwnedDecodeRejection::EmptyWorkBudget
                            }
                            OwnedTermVisitCursorRejection::Visitor(rejection) => {
                                OwnedDecodeRejection::Document(rejection)
                            }
                            OwnedTermVisitCursorRejection::Storage => OwnedDecodeRejection::Storage,
                            OwnedTermVisitCursorRejection::Projection => {
                                OwnedDecodeRejection::Projection
                            }
                            OwnedTermVisitCursorRejection::Resource => {
                                OwnedDecodeRejection::Resource
                            }
                            OwnedTermVisitCursorRejection::PrivateTerm => {
                                OwnedDecodeRejection::PrivateTerm
                            }
                            OwnedTermVisitCursorRejection::MagicReferenceSave(_) => {
                                OwnedDecodeRejection::MagicReference
                            }
                            OwnedTermVisitCursorRejection::Terminal => {
                                OwnedDecodeRejection::Terminal
                            }
                        };
                        OwnedDecodeProgress::Failed {
                            source: cursor.into_source(),
                            rejection,
                            work_charged: failure.work_charged,
                        }
                    }
                }
            }
            OwnedDecodePhase::Decoding {
                source,
                document,
                mut state,
            } => match T::resume_decode(&mut state, &document, work_budget) {
                SelectedDecodeProgress::Pending { work_charged } => OwnedDecodeProgress::Pending {
                    session: Self {
                        phase: OwnedDecodePhase::Decoding {
                            source,
                            document,
                            state,
                        },
                    },
                    work_charged,
                },
                SelectedDecodeProgress::NeedCapacity {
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
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                } => OwnedDecodeProgress::Ready {
                    source,
                    value,
                    work_charged,
                },
                SelectedDecodeProgress::Failed {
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

#[cfg(test)]
mod tests {
    use core::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_bif_traits::{
        NifCallTermDocument, NifLoadFunHeader, NifLoadFunKind, NifLoadTermDocument,
        NifLoadTermDocumentParts, NifLoadTermNode, NifLoadTermNodeId, NifLoadTermNodeKind,
    };
    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::{
        AtomIndex, SchedulerTermLease, TermBuildRootMap, TermDomainOwner, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry,
    };

    use super::*;
    #[cfg(feature = "derive")]
    use crate::{Decode, Encode};

    #[cfg(feature = "derive")]
    #[derive(Encode)]
    #[term(tuple)]
    struct SelectedEnvelope {
        sequence: u64,
        payload: OwnedTerm,
    }

    struct SelectedCanonicalMap;

    impl Encode for SelectedCanonicalMap {
        fn encode_selected<'build>(
            &self,
            context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            let first_key = context.atom(Atom::known("zeta"))?;
            let first_value = context.signed(1)?;
            let second_key = context.atom(Atom::known("alpha"))?;
            let second_value = context.signed(2)?;
            context.canonical_map(
                &[(first_key, first_value), (second_key, second_value)],
                CanonicalMapBuildBudget::new(2, 8, usize::MAX, usize::MAX),
            )
        }
    }

    struct ImpossibleRoles;

    impl Encode for ImpossibleRoles {
        fn selected_owned_role_count(&self) -> usize {
            usize::MAX
        }

        fn encode_selected<'build>(
            &self,
            _context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            unreachable!("impossible exact role storage rejects before plan construction")
        }
    }

    struct RejectedSource(Arc<AtomicUsize>);

    impl Encode for RejectedSource {
        fn selected_owned_role_count(&self) -> usize {
            usize::MAX
        }

        fn encode_selected<'build>(
            &self,
            _context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            unreachable!("impossible role storage rejects before encoding")
        }
    }

    impl Drop for RejectedSource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn off_thread_source_is_send_and_returns_exact_rejected_value() {
        fn assert_send<T: Send>() {}
        assert_send::<SelectedEncodeSource>();

        let drops = Arc::new(AtomicUsize::new(0));
        let failure = SelectedEncodeSource::from_owned(RejectedSource(Arc::clone(&drops)))
            .seal()
            .expect_err("impossible role storage rejects the typed source");
        let (source, formed_roles) = failure.into_parts();
        assert!(source.is::<RejectedSource>());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(formed_roles);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(source);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "derive")]
    #[derive(Decode)]
    #[term(tuple)]
    #[allow(dead_code)]
    struct SelectedDecodeEnvelope {
        sequence: u64,
        enabled: bool,
    }

    #[cfg(feature = "derive")]
    #[derive(Decode)]
    #[allow(dead_code)]
    struct SelectedMapEnvelope {
        sequence: u64,
        enabled: bool,
        optional: Option<u32>,
    }

    #[cfg(feature = "derive")]
    #[derive(Debug, PartialEq, Eq, Decode)]
    enum SelectedProtocol {
        Stop,
        Ping(u64),
        #[term(tuple)]
        Status {
            sequence: u64,
            enabled: bool,
        },
    }

    #[cfg(feature = "derive")]
    fn assert_selected_decode<T: Decode>() {}

    struct OwnedFixture {
        _runtime: VmIdentityRuntimeOwner,
        _owner: TermDomainOwner,
        _lease: SchedulerTermLease,
    }

    fn materialize_in_domain(
        plan: PreparedTermBuildPlan,
        identity_domain: VmIdentityDomain,
        heap_capacity: Option<usize>,
    ) -> (OwnedTerm, OwnedFixture) {
        let runtime = VmIdentityRuntimeOwner::new(identity_domain);
        let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = match heap_capacity {
            Some(capacity) => ProcessHeap::with_capacity_in_term_domain(&lease, capacity).unwrap(),
            None => ProcessHeap::new_in_term_domain(&lease).unwrap(),
        };
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                        |atom| Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
            })
            .unwrap();
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        let owned = heap
            .with_term_scope(|mut scope| scope.detach_owned_term(&lease, output))
            .unwrap();
        drop(heap);
        (
            owned,
            OwnedFixture {
                _runtime: runtime,
                _owner: owner,
                _lease: lease,
            },
        )
    }

    fn materialize(plan: PreparedTermBuildPlan) -> (OwnedTerm, OwnedFixture) {
        materialize_in_domain(plan, VmIdentityDomain::new(), None)
    }

    #[test]
    fn selected_option_codec_distinguishes_nil_atom_from_empty_list() {
        for expected in [None, Some(Vec::<u8>::new()), Some(vec![7])] {
            let recipe = SelectedEncodeRecipe::try_from_owned(expected.clone())
                .unwrap_or_else(|_| panic!("optional list recipe"));
            let (roles, plan) = recipe.into_parts();
            assert!(roles.is_empty());
            let (source, _fixture) = materialize(plan);
            let (_, document) = project_document(OwnedTermDocumentSession::new(source.clone()));
            match &expected {
                None => assert!(matches!(
                    document.kind(document.root()),
                    Some(SelectedNodeKind::Atom(value)) if value.as_str() == "nil"
                )),
                Some(values) if values.is_empty() => assert!(matches!(
                    document.kind(document.root()),
                    Some(SelectedNodeKind::Nil)
                )),
                Some(_) => {}
            }
            let mut state = Option::<Vec<u8>>::begin_decode(&document, document.root()).unwrap();
            assert!(matches!(
                Option::<Vec<u8>>::resume_decode(&mut state, &document, 0),
                SelectedDecodeProgress::Pending { work_charged: 0 }
            ));
            let (_, actual) = drive::<Option<Vec<u8>>>(OwnedDecodeSession::new(source));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn selected_machine_integer_codec_round_trips_canonical_full_ranges() {
        for expected in [
            i64::MIN,
            -(1i64 << 60) - 1,
            -(1i64 << 60),
            (1i64 << 60) - 1,
            1i64 << 60,
            i64::MAX,
        ] {
            let recipe = SelectedEncodeRecipe::try_from_owned(expected)
                .unwrap_or_else(|_| panic!("signed integer recipe"));
            let (roles, plan) = recipe.into_parts();
            assert!(roles.is_empty());
            let (source, _fixture) = materialize(plan);
            let (_, actual) = drive::<i64>(OwnedDecodeSession::new(source));
            assert_eq!(actual, expected);
        }
        let recipe = SelectedEncodeRecipe::try_from_owned(u64::MAX)
            .unwrap_or_else(|_| panic!("unsigned integer recipe"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_, actual) = drive::<u64>(OwnedDecodeSession::new(source));
        assert_eq!(actual, u64::MAX);
    }

    #[test]
    fn selected_machine_integer_decode_rejects_values_outside_target_range() {
        for value in [
            BigInt::from(i64::MAX) + 1u8,
            BigInt::from(i64::MIN) - 1u8,
            BigInt::from(1u8) << 128,
        ] {
            let recipe = SelectedEncodeRecipe::try_from_owned(value)
                .unwrap_or_else(|_| panic!("out-of-range integer recipe"));
            let (roles, plan) = recipe.into_parts();
            assert!(roles.is_empty());
            let (source, _fixture) = materialize(plan);
            let (_, document) = project_document(OwnedTermDocumentSession::new(source));
            let mut state = i64::begin_decode(&document, document.root()).unwrap();
            assert!(matches!(
                i64::resume_decode(&mut state, &document, 1),
                SelectedDecodeProgress::Failed {
                    work_charged: 1,
                    ..
                }
            ));
        }
        let source = OwnedTerm::portable_small(-1).expect("negative canonical immediate");
        let (_, document) = project_document(OwnedTermDocumentSession::new(source));
        let mut state = u64::begin_decode(&document, document.root()).unwrap();
        assert!(matches!(
            u64::resume_decode(&mut state, &document, 1),
            SelectedDecodeProgress::Failed {
                work_charged: 1,
                ..
            }
        ));
    }

    #[test]
    fn beam_exception_display_preserves_compound_reason_semantics() {
        let source = Arc::new(NifCallTermDocument::map(vec![(
            Arc::new(NifCallTermDocument::Atom(Atom::known("bad value"))),
            Arc::new(NifCallTermDocument::cons(
                Arc::new(NifCallTermDocument::Integer(7_u8.into())),
                Arc::new(NifCallTermDocument::Nil),
            )),
        )]));
        let recipe = SelectedEncodeRecipe::try_from_owned(source)
            .unwrap_or_else(|_| panic!("compound exception recipe"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (reason, _fixture) = materialize(plan);
        let exception = BeamException {
            class: ExceptionClass::Error,
            reason,
            stacktrace: OwnedTerm::portable_nil(),
        };
        assert_eq!(exception.to_string(), "error:#{'bad value'=>[7|[]]}");
        assert_eq!(exception.to_string(), "error:#{'bad value'=>[7|[]]}");
    }

    #[test]
    fn selected_resource_codec_keeps_one_exact_allocation_and_typed_rejection() {
        struct Tracked(Arc<AtomicUsize>);

        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let source = Resource::new_unregistered(Tracked(Arc::clone(&drops)));
        let expected = source.as_resource_ref();
        let recipe = SelectedEncodeRecipe::try_from_borrowed(&source)
            .unwrap_or_else(|_| panic!("resource encodes into a selected plan"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty(), "resource owns no imported term roles");
        let (owned, fixture) = materialize(plan);
        let projected = owned
            .as_resource_ref()
            .expect("sealed resource root validates")
            .expect("root is a resource");
        assert!(projected.ptr_eq(&expected));

        let (owned, decoded) = drive::<Resource<Tracked>>(OwnedDecodeSession::new(owned));
        assert!(decoded.as_resource_ref().ptr_eq(&expected));
        assert!(
            decoded
                .with_value(|value| Arc::ptr_eq(&value.0, &drops))
                .unwrap()
        );

        match OwnedDecodeSession::<Resource<u64>>::new(owned.clone()).resume(1) {
            OwnedDecodeProgress::Failed {
                source: rejected,
                rejection: OwnedDecodeRejection::Typed(_),
                work_charged: 1,
            } => drop(rejected),
            _ => panic!("a different resource type must reject and return its owner"),
        }
        match OwnedDecodeSession::<Resource<Tracked>>::new(OwnedTerm::portable_small(7).unwrap())
            .resume(1)
        {
            OwnedDecodeProgress::Failed {
                rejection: OwnedDecodeRejection::Typed(_),
                work_charged: 1,
                ..
            } => {}
            _ => panic!("a non-resource term must reject in one bounded step"),
        }

        drop(projected);
        drop(expected);
        drop(source);
        drop(decoded);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(owned);
        drop(fixture);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    fn local_fun_callback_document(
        identity_domain: &VmIdentityDomain,
        tuple_depth: usize,
    ) -> Arc<NifCallTermDocument> {
        let fun_node = tuple_depth;
        let value_node = fun_node + 1;
        let mut nodes = Vec::new();
        nodes.reserve_exact(tuple_depth + 2);
        for index in 0..tuple_depth {
            nodes.push(NifLoadTermNode {
                kind: NifLoadTermNodeKind::Tuple { arity: 1 },
                parent: index.checked_sub(1).map(NifLoadTermNodeId),
                first_child: Some(NifLoadTermNodeId(index + 1)),
                last_child: Some(NifLoadTermNodeId(index + 1)),
                next_sibling: None,
            });
        }
        nodes.push(NifLoadTermNode {
            kind: NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                kind: NifLoadFunKind::Local,
                module: Atom::known("callback_fun"),
                function: Atom::known("callback_fun"),
                arity: 1,
                fun_label: u32::MAX,
                index: 11,
                old_index: 13,
                old_uniq: 17,
                new_uniq: Some([7; 16]),
                creator: Some(
                    identity_domain
                        .mint_pid(0, 0)
                        .expect("the callback VM has an init pid"),
                ),
                env_len: 1,
            }),
            parent: tuple_depth.checked_sub(1).map(NifLoadTermNodeId),
            first_child: Some(NifLoadTermNodeId(value_node)),
            last_child: Some(NifLoadTermNodeId(value_node)),
            next_sibling: None,
        });
        nodes.push(NifLoadTermNode {
            kind: NifLoadTermNodeKind::Small(7),
            parent: Some(NifLoadTermNodeId(fun_node)),
            first_child: None,
            last_child: None,
            next_sibling: None,
        });
        let document = Arc::new(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes,
                root: NifLoadTermNodeId(0),
                limbs: Vec::new(),
                bytes: Vec::new(),
                native_field_names: Vec::new(),
            },
        ));
        Arc::new(NifCallTermDocument::Bounded {
            node: document.root(),
            document,
        })
    }

    fn assert_projected_local_fun(
        projected: &SelectedTermDocument,
        node: SelectedNodeId,
        expected_creator: &dreamvm_term::Pid,
    ) {
        let SelectedNodeKind::Fun(header) = projected.kind(node).expect("local fun node") else {
            panic!("materialized callback node must remain a local fun")
        };
        assert_eq!(header.kind, NifLoadFunKind::Local);
        assert_eq!(header.module.as_str(), "callback_fun");
        assert_eq!(header.function.as_str(), "callback_fun");
        assert_eq!(header.arity, 1);
        assert_eq!(header.fun_label, u32::MAX);
        assert_eq!(header.index, 11);
        assert_eq!(header.old_index, 13);
        assert_eq!(header.old_uniq, 17);
        assert_eq!(header.new_uniq, Some([7; 16]));
        assert_eq!(header.creator.as_ref(), Some(expected_creator));
        assert_eq!(header.env_len, 1);
        let value = projected.child_at(node, 0).expect("one captured value");
        assert_eq!(projected.kind(value), Some(&SelectedNodeKind::Small(7)));
    }

    fn drive<T: Decode>(mut session: OwnedDecodeSession<T>) -> (OwnedTerm, T) {
        loop {
            match session.resume(2) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::Ready { source, value, .. } => return (source, value),
                OwnedDecodeProgress::Failed { rejection, .. } => {
                    panic!("selected decode rejected: {rejection:?}")
                }
            }
        }
    }

    fn project_document(
        mut session: OwnedTermDocumentSession,
    ) -> (OwnedTerm, SelectedTermDocument) {
        loop {
            match session.resume(4) {
                OwnedTermDocumentProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending,
                    request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::Ready {
                    source, document, ..
                } => return (source, document),
                OwnedTermDocumentProgress::Failed { rejection, .. } => {
                    panic!("callback document rejected: {rejection:?}")
                }
            }
        }
    }

    fn project_semantic_document(
        mut session: SelectedSemanticTermDocumentSession,
    ) -> (
        SelectedSemanticTermDocumentSource,
        SelectedSemanticTermDocument,
        usize,
        usize,
    ) {
        let mut slices = 0usize;
        let mut cursor_reservations = 0usize;
        loop {
            slices = slices.saturating_add(1);
            match session.resume() {
                SelectedSemanticTermDocumentProgress::Pending {
                    session: pending, ..
                } => session = pending,
                SelectedSemanticTermDocumentProgress::NeedCapacity {
                    session: pending,
                    request: SelectedSemanticTermDocumentCapacityRequest::CursorWork(required),
                    ..
                } => {
                    cursor_reservations = cursor_reservations.saturating_add(1);
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                SelectedSemanticTermDocumentProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                SelectedSemanticTermDocumentProgress::Ready {
                    source, document, ..
                } => return (source, document, slices, cursor_reservations),
                SelectedSemanticTermDocumentProgress::Failed { rejection, .. } => {
                    panic!("semantic document rejected: {rejection:?}")
                }
            }
        }
    }

    fn unordered_callback_map() -> Arc<NifCallTermDocument> {
        let document = Arc::new(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes: vec![
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Map { pair_count: 2 },
                        parent: None,
                        first_child: Some(NifLoadTermNodeId(1)),
                        last_child: Some(NifLoadTermNodeId(4)),
                        next_sibling: None,
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Atom(Atom::known("zeta")),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: Some(NifLoadTermNodeId(2)),
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Small(1),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: Some(NifLoadTermNodeId(3)),
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Atom(Atom::known("alpha")),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: Some(NifLoadTermNodeId(4)),
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Small(2),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: None,
                    },
                ],
                root: NifLoadTermNodeId(0),
                limbs: Vec::new(),
                bytes: Vec::new(),
                native_field_names: Vec::new(),
            },
        ));
        Arc::new(NifCallTermDocument::Bounded {
            node: document.root(),
            document,
        })
    }

    #[test]
    fn bounded_scalar_decode_preserves_the_exact_source() {
        let source = OwnedTerm::portable_small(42).expect("portable small");
        let (source, value) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(value, 42);
        let (_source, second) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(second, 42);
    }

    #[test]
    fn bounded_document_session_seals_the_canonical_callback_carrier() {
        let source = OwnedTerm::portable_small(42).expect("portable small");
        let mut session = OwnedTermDocumentSession::new(source);
        let (source, document) = loop {
            match session.resume(1) {
                OwnedTermDocumentProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending,
                    request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::Ready {
                    source, document, ..
                } => break (source, document),
                OwnedTermDocumentProgress::Failed { rejection, .. } => {
                    panic!("callback document rejected: {rejection:?}")
                }
            }
        };
        assert!(matches!(
            document.kind(document.root()),
            Some(SelectedNodeKind::Small(42))
        ));
        let (_source, value) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(value, 42);
    }

    #[test]
    fn selected_hash_map_decode_preserves_children_under_small_work_slices() {
        let expected = std::collections::HashMap::from([
            ("alpha".to_owned(), vec![1_u64, 2, 3]),
            ("omega".to_owned(), vec![4_u64]),
        ]);
        let recipe = SelectedEncodeRecipe::try_from_owned(expected.clone())
            .unwrap_or_else(|_| panic!("prepare generic canonical map"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_source, document) = project_document(OwnedTermDocumentSession::new(source));
        type Map = std::collections::HashMap<String, Vec<u64>>;
        let mut state = Map::begin_decode(&document, document.root()).expect("begin generic map");
        let mut yielded = false;
        loop {
            match Map::resume_decode(&mut state, &document, 1) {
                SelectedDecodeProgress::Pending { work_charged } => {
                    assert!(work_charged <= 1);
                    yielded = true;
                }
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    assert!(yielded);
                    assert_eq!(value, expected);
                    break;
                }
                SelectedDecodeProgress::NeedCapacity { .. } => {
                    panic!("small map storage admission")
                }
                SelectedDecodeProgress::Failed { error, .. } => {
                    panic!("generic map rejected: {error}")
                }
            }
        }
        type Wrong = std::collections::HashMap<String, u64>;
        let mut state = Wrong::begin_decode(&document, document.root()).expect("map shape");
        loop {
            match Wrong::resume_decode(&mut state, &document, 1) {
                SelectedDecodeProgress::Pending { work_charged } => assert!(work_charged <= 1),
                SelectedDecodeProgress::Failed {
                    error,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    assert_eq!(error, ConvError::wrong_type("u64", "cons"));
                    break;
                }
                _ => panic!("list cannot decode as an integer map value"),
            }
        }
    }

    #[cfg(feature = "derive")]
    #[test]
    fn selected_derive_decodes_protocol_shapes() {
        assert_selected_decode::<SelectedDecodeEnvelope>();
        assert_selected_decode::<SelectedMapEnvelope>();
        assert_selected_decode::<SelectedProtocol>();
        let source = OwnedTerm::portable_atom(Atom::known("stop"));
        let (_source, value) = drive::<SelectedProtocol>(OwnedDecodeSession::new(source));
        assert_eq!(value, SelectedProtocol::Stop);
    }

    #[test]
    fn malformed_decode_and_capacity_refusal_return_the_exact_source() {
        let source = OwnedTerm::portable_atom(Atom::known("not_an_integer"));
        let mut session = OwnedDecodeSession::<i64>::new(source);
        let source = loop {
            match session.resume(1) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::Failed { source, .. } => break source,
                OwnedDecodeProgress::Ready { .. } => {
                    panic!("atom-to-integer decode must fail")
                }
            }
        };
        let (_source, atom) = drive::<Atom>(OwnedDecodeSession::new(source));
        assert_eq!(atom.as_str(), "not_an_integer");

        let source = OwnedTerm::portable_atom(Atom::known("capacity_source"));
        let failure =
            match OwnedDecodeSession::<Atom>::new(source).reserve_cursor_capacity(usize::MAX) {
                Ok(_) => panic!("impossible cursor capacity must be rejected"),
                Err(failure) => failure,
            };
        let (_source, atom) = drive::<Atom>(failure.session);
        assert_eq!(atom.as_str(), "capacity_source");
    }

    #[test]
    fn deep_selected_lists_decode_in_bounded_slices() {
        const LENGTH: i64 = 2_048;
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let mut list = builder.nil()?;
            for value in (0..LENGTH).rev() {
                let head = builder.small(value)?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        let (source, _fixture) = materialize(plan);
        let (_source, values) = drive::<Vec<i64>>(OwnedDecodeSession::new(source));
        assert_eq!(values.len(), LENGTH as usize);
        assert_eq!(values.first(), Some(&0));
        assert_eq!(values.last(), Some(&(LENGTH - 1)));
    }

    #[cfg(feature = "derive")]
    #[test]
    fn selected_encode_recipe_keeps_owned_roles_outside_the_plan() {
        let payload = OwnedTerm::portable_atom(Atom::known("payload"));
        let recipe = SelectedEncodeRecipe::try_from_owned(SelectedEnvelope {
            sequence: 7,
            payload,
        })
        .unwrap_or_else(|_| panic!("selected recipe"));
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
        let (_role, decoded) = drive::<Atom>(OwnedDecodeSession::new(
            roles.into_iter().next().expect("payload role"),
        ));
        assert_eq!(decoded.as_str(), "payload");
    }

    #[test]
    fn composite_role_arity_saturates_before_exact_storage_admission() {
        let value = (ImpossibleRoles, ImpossibleRoles);
        assert_eq!(value.selected_owned_role_count(), usize::MAX);
        let failure = match SelectedEncodeRecipe::try_from_owned(value) {
            Ok(_) => panic!("impossible exact role storage must reject"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure.rejection,
            SelectedEncodeRejection::Storage
        ));
        assert!(failure.owned_roles.is_empty());
        let (_left, _right) = failure.source;
    }

    #[test]
    fn selected_encode_context_delegates_bounded_canonical_maps() {
        let recipe =
            SelectedEncodeRecipe::try_from_owned(SelectedCanonicalMap).unwrap_or_else(|failure| {
                panic!("selected canonical map recipe: {:?}", failure.rejection)
            });
        let (roles, _plan) = recipe.into_parts();
        assert!(roles.is_empty());
    }

    #[test]
    fn selected_semantic_document_atom_is_canonical_and_source_free() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let left = SelectedSemanticTermDocument::from(Atom::known("registry_name"));
        let right = SelectedSemanticTermDocument::from(Atom::known("registry_name"));
        assert_eq!(left, right);
        let mut left_hash = DefaultHasher::new();
        left.hash(&mut left_hash);
        let mut right_hash = DefaultHasher::new();
        right.hash(&mut right_hash);
        assert_eq!(left_hash.finish(), right_hash.finish());
        let recipe = SelectedEncodeRecipe::try_from_owned(left)
            .unwrap_or_else(|failure| panic!("semantic atom recipe: {:?}", failure.rejection));
        assert!(recipe.into_parts().0.is_empty());
    }

    #[test]
    fn selected_semantic_document_types_are_thread_safe_and_continuations_are_move_only() {
        fn assert_send<T: Send>() {}
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<SelectedSemanticTermDocument>();
        assert_send::<SelectedSemanticTermDocumentSource>();
        assert_send::<SelectedSemanticTermDocumentSession>();
        assert_send::<SelectedSemanticTermDocumentCapacityFailure>();
    }

    #[test]
    fn selected_semantic_document_capacity_failure_recovers_the_exact_source() {
        let expected = Atom::known("capacity_source");
        let source = OwnedTerm::portable_atom(expected.clone());
        let failure = match SelectedSemanticTermDocumentSession::new(source)
            .reserve_cursor_capacity(usize::MAX)
        {
            Ok(_) => panic!("impossible cursor allocation must reject"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            SelectedSemanticTermDocumentCapacityRejection::Storage
        );

        let source = failure.session.into_source().into_owned();
        let (source, decoded) = drive::<Atom>(OwnedDecodeSession::new(source));
        assert_eq!(decoded, expected);
        assert_eq!(source.as_portable_atom(), Some(&expected));
    }

    #[test]
    fn selected_semantic_document_work_limit_recovers_the_exact_source() {
        let expected = Atom::known("work_limit_source");
        let source = OwnedTerm::portable_atom(expected.clone());
        let session = SelectedSemanticTermDocumentSession::from_session(
            dreamvm_bif_traits::NifLoadTermDocumentSession::new(source),
            0,
        );
        let source = match session.resume() {
            SelectedSemanticTermDocumentProgress::Failed {
                source,
                rejection: SelectedSemanticTermDocumentRejection::WorkLimit,
                work_charged: 0,
            } => source,
            _ => panic!("zero total work must return the typed work-limit terminal"),
        };

        let source = source.into_owned();
        let (source, decoded) = drive::<Atom>(OwnedDecodeSession::new(source));
        assert_eq!(decoded, expected);
        assert_eq!(source.as_portable_atom(), Some(&expected));
    }

    #[test]
    fn selected_semantic_document_unfinished_drop_and_explicit_retirement_are_contained() {
        let drop_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(SelectedSemanticTermDocumentSession::new(
                OwnedTerm::portable_atom(Atom::known("unfinished_source")),
            ));
        }));
        assert!(drop_result.is_ok());

        let retire_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            SelectedSemanticTermDocumentSource::from_owned(OwnedTerm::portable_atom(Atom::known(
                "explicitly_retired_source",
            )))
            .retire()
        }));
        assert_eq!(retire_result.expect("retirement remains contained"), Ok(()));
    }

    #[test]
    fn selected_semantic_document_projection_is_multislice_and_exact() {
        const DEPTH: usize = 300;

        let identity_domain = VmIdentityDomain::new();
        let callback_document = local_fun_callback_document(&identity_domain, DEPTH);
        let recipe = SelectedEncodeRecipe::try_from_borrowed(&callback_document)
            .unwrap_or_else(|_| panic!("semantic source recipe must seal"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (materialized, fixture) =
            materialize_in_domain(plan, identity_domain.clone(), Some(DEPTH * 3));
        let (source, semantic, slices, cursor_reservations) =
            project_semantic_document(SelectedSemanticTermDocumentSession::new(materialized));
        assert!(slices > 1);
        assert!(
            cursor_reservations > 0,
            "the same deep session must observe, reserve, and resume CursorWork"
        );
        assert_eq!(semantic.0, *callback_document);

        let roundtrip = SelectedEncodeRecipe::try_from_owned(semantic)
            .unwrap_or_else(|failure| panic!("semantic roundtrip: {:?}", failure.rejection));
        assert!(roundtrip.into_parts().0.is_empty());
        source.retire().expect("materialized source retires");
        drop(callback_document);
        drop(fixture);
    }

    #[test]
    fn flat_call_list_materializes_iteratively_with_exact_tail() {
        const CELLS: usize = 8_192;
        let heads = (0..CELLS)
            .map(|index| Arc::new(NifCallTermDocument::Integer(index.into())))
            .collect();
        let document = Arc::new(NifCallTermDocument::flat_list(
            heads,
            Arc::new(NifCallTermDocument::Nil),
        ));
        let recipe = SelectedEncodeRecipe::try_from_owned(Arc::clone(&document))
            .unwrap_or_else(|failure| panic!("flat list recipe: {:?}", failure.rejection));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, fixture) =
            materialize_in_domain(plan, VmIdentityDomain::new(), Some(CELLS * 4));
        let (_source, built) = project_document(OwnedTermDocumentSession::new(source));
        let mut cursor = built.root();
        for index in 0..CELLS {
            assert!(matches!(
                built.kind(cursor),
                Some(NifLoadTermNodeKind::Cons)
            ));
            let head = built.child_at(cursor, 0).expect("head");
            assert!(matches!(
                built.kind(head),
                Some(NifLoadTermNodeKind::Small(value)) if *value == index as i64
            ));
            cursor = built.child_at(cursor, 1).expect("tail");
        }
        assert!(matches!(built.kind(cursor), Some(NifLoadTermNodeKind::Nil)));
        drop(document);
        drop(fixture);
    }

    #[test]
    fn callback_materialization_canonicalizes_unordered_map_keys() {
        let recipe = SelectedEncodeRecipe::try_from_owned(unordered_callback_map())
            .unwrap_or_else(|failure| panic!("callback map recipe: {:?}", failure.rejection));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_source, document) = project_document(OwnedTermDocumentSession::new(source));
        let root = document.root();
        assert_eq!(document.map_pair_count(root), Some(2));
        // Resident flat maps use the receiving registry's atom ranks. The
        // portable callback document's lexical key order is not that layout.
        let mut expected = [
            (atom_registry::intern_atom(&Atom::known("alpha")), 2),
            (atom_registry::intern_atom(&Atom::known("zeta")), 1),
        ];
        expected.sort_unstable_by_key(|(key, _)| key.index());
        for (ordinal, (key, value)) in expected.iter().enumerate() {
            assert_eq!(
                document.atom_name(document.child_at(root, ordinal * 2).expect("map key")),
                Some(key.atom().as_str()),
            );
            assert!(matches!(
                document.kind(document.child_at(root, ordinal * 2 + 1).expect("map value")),
                Some(NifLoadTermNodeKind::Small(actual)) if actual == value,
            ));
        }
    }

    #[test]
    fn constructed_callback_cons_and_map_materialize_through_selected_builder() {
        let source = Arc::new(NifCallTermDocument::map(vec![(
            Arc::new(NifCallTermDocument::Atom(Atom::known("payload"))),
            Arc::new(NifCallTermDocument::cons(
                Arc::new(NifCallTermDocument::Integer(7_u8.into())),
                Arc::new(NifCallTermDocument::Nil),
            )),
        )]));
        let recipe = SelectedEncodeRecipe::try_from_owned(source).unwrap_or_else(|failure| {
            panic!("constructed callback recipe: {:?}", failure.rejection)
        });
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_source, document) = project_document(OwnedTermDocumentSession::new(source));
        let root = document.root();
        assert_eq!(document.map_pair_count(root), Some(1));
        assert_eq!(
            document.atom_name(document.child_at(root, 0).expect("map key")),
            Some("payload")
        );
        let list = document.child_at(root, 1).expect("map value");
        assert!(matches!(
            document.kind(list),
            Some(NifLoadTermNodeKind::Cons)
        ));
        assert!(matches!(
            document.kind(document.child_at(list, 0).expect("list head")),
            Some(NifLoadTermNodeKind::Small(7))
        ));
        assert!(matches!(
            document.kind(document.child_at(list, 1).expect("list tail")),
            Some(NifLoadTermNodeKind::Nil)
        ));
    }

    #[test]
    fn constructed_callback_magic_reference_retains_payload_at_destination() {
        let identity_domain = VmIdentityDomain::new();
        let identity = identity_domain
            .mint_ref([31, 0, 0])
            .expect("one resource reference identity");
        let program = Arc::new(41_u8);
        let observer = Arc::downgrade(&program);
        let source = Arc::new(NifCallTermDocument::MagicReference {
            identity: identity.clone(),
            payload: MagicPayload::new(program),
        });
        let recipe = SelectedEncodeRecipe::try_from_owned(source)
            .unwrap_or_else(|failure| panic!("magic callback recipe: {:?}", failure.rejection));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (owned, fixture) = materialize_in_domain(plan, identity_domain, None);
        assert!(observer.upgrade().is_some());
        let (owned, projected) = project_document(OwnedTermDocumentSession::new(owned));
        assert_eq!(
            projected.kind(projected.root()),
            Some(&SelectedNodeKind::Reference(identity))
        );
        drop(owned);
        drop(fixture);
        assert!(observer.upgrade().is_none());
    }

    #[test]
    fn callback_materialization_preserves_a_local_fun_and_its_environment() {
        let identity_domain = VmIdentityDomain::new();
        let expected_creator = identity_domain
            .mint_pid(0, 0)
            .expect("the callback VM has an init pid");
        let source = local_fun_callback_document(&identity_domain, 0);
        let recipe = SelectedEncodeRecipe::try_from_borrowed(&source)
            .unwrap_or_else(|_| panic!("local fun callback recipe must seal"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (materialized, fixture) = materialize_in_domain(plan, identity_domain, Some(16));
        let (materialized_source, projected) =
            project_document(OwnedTermDocumentSession::new(materialized));
        assert_projected_local_fun(&projected, projected.root(), &expected_creator);
        drop(source);
        drop(projected);
        drop(materialized_source);
        drop(fixture);
    }

    #[test]
    fn callback_materialization_handles_deep_documents_on_a_small_stack() {
        std::thread::Builder::new()
            .name("deep-selected-callback-materialization".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                const DEPTH: usize = 1_000;
                let identity_domain = VmIdentityDomain::new();
                let expected_creator = identity_domain
                    .mint_pid(0, 0)
                    .expect("the callback VM has an init pid");
                let source = local_fun_callback_document(&identity_domain, DEPTH);
                let recipe = SelectedEncodeRecipe::try_from_borrowed(&source)
                    .unwrap_or_else(|_| panic!("deep callback recipe must seal"));
                let (roles, plan) = recipe.into_parts();
                assert!(roles.is_empty());
                let runtime = VmIdentityRuntimeOwner::new(identity_domain);
                let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
                let mut heap =
                    ProcessHeap::with_capacity_in_term_domain(&lease, DEPTH.saturating_mul(3))
                        .expect("deep callback destination heap");
                let commit = heap
                    .with_term_scope(|mut scope| {
                        scope
                            .prepare_term_build(
                                &lease,
                                plan,
                                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                                    .unwrap(),
                                |atom: Atom| {
                                    Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom))
                                },
                                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                            )
                            .unwrap()
                            .build()
                    })
                    .expect("deep callback materialization must complete");
                let mut result = heap.with_term_scope(|scope| scope.nil());
                commit.into_parts().0.publish_into(&mut result);
                let materialized = heap
                    .with_term_scope(|mut scope| scope.detach_owned_term(&lease, result))
                    .expect("deep callback result must detach");
                drop(heap);
                let (materialized_source, projected) =
                    project_document(OwnedTermDocumentSession::new(materialized));
                let mut node = projected.root();
                for _ in 0..DEPTH {
                    node = projected.child_at(node, 0).expect("one tuple child");
                }
                assert_projected_local_fun(&projected, node, &expected_creator);
                drop(source);
                drop(projected);
                drop(materialized_source);
                drop(lease);
                drop(owner);
                drop(runtime);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
