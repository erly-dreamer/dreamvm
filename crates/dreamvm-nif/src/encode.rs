//! Destination-neutral term staging and recipe preparation.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_term::{
    BuiltTerm, CanonicalMapBuildBudget, MagicPayload, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedTerm, Pid, Port, PreparedTermBuildPlan, Ref, RegionSetTermBuildRejection,
    TermBuildRootCohort, TermBuilder, VmIdentityDomain,
};
use erly_symbols::Atom;
use num_bigint::BigInt;

use crate::decode::identity_rejection;
use crate::traits::Encode;
use crate::types::Bytes;

/// Opaque destination-plan encoding context used by selected codec impls.
#[doc(hidden)]
pub struct EncodeContext<'build, 'roles> {
    pub(crate) builder: &'roles mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
    owned_roles: &'roles mut Vec<OwnedTerm>,
    identity_domain: Option<&'roles VmIdentityDomain>,
}

impl<'build> EncodeContext<'build, '_> {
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
            Some(domain) => {
                let foreign = value.is_internal() && value.local_parts(domain).is_none();
                let value = if foreign {
                    Pid::external(value.to_erly())
                } else {
                    value
                };
                value.retained_in(domain).map_err(|error| {
                    identity_rejection(error, RegionSetTermBuildRejection::PidIdentity)
                })?
            }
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
            Some(domain) => {
                let foreign = value.is_internal() && value.local_parts(domain).is_none();
                let value = if foreign {
                    Ref::external(value.to_erly())
                } else {
                    value
                };
                value.retained_in(domain).map_err(|error| {
                    identity_rejection(error, RegionSetTermBuildRejection::RefIdentity)
                })?
            }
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
            Some(domain) => {
                let foreign = value.is_internal() && value.local_parts(domain).is_none();
                let value = if foreign {
                    Port::external(value.to_erly())
                } else {
                    value
                };
                value.retained_in(domain).map_err(|error| {
                    identity_rejection(error, RegionSetTermBuildRejection::PortIdentity)
                })?
            }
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

impl Encode for Arc<dreamvm_bif_traits::NifCallTermDocument> {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        encode_nif_call_term(self, context)
    }
}

type NifCallBuildSource<'a> = dreamvm_bif_traits::NifCallDocumentView<'a>;

enum NifCallBuildWork<'a> {
    Visit(NifCallBuildSource<'a>),
    Finish {
        source: NifCallBuildSource<'a>,
        child_count: usize,
    },
}

const NIF_CALL_MAP_MAX_PAIRS: usize = 4_096;
const NIF_CALL_MAP_MAX_COMPARISONS: usize = 131_072;

/// Bound a call-document map by its pair and comparison counts only.
///
/// The builder's semantic-work estimate is quadratic in the summed key size,
/// so any fixed ceiling refuses ordinary maps (15 thirty-byte binary keys, 129
/// integer keys). The document is already bounded where it was admitted, and
/// map encoding takes the same stance for typed values.
const fn nif_call_map_budget() -> CanonicalMapBuildBudget {
    CanonicalMapBuildBudget::new(
        NIF_CALL_MAP_MAX_PAIRS,
        NIF_CALL_MAP_MAX_COMPARISONS,
        usize::MAX,
        usize::MAX,
    )
}

pub(crate) fn encode_nif_call_term<'build>(
    source: &dreamvm_bif_traits::NifCallTermDocument,
    context: &mut EncodeContext<'build, '_>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    use dreamvm_bif_traits::{FunKind, NifCallTermDocument as CallDocument, TermNodeKind as Kind};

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
                                let limbs = document
                                    .limbs(*limbs)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                context
                                    .bigint(dreamvm_bif_traits::bigint_from_limbs(*sign, limbs))?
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
                let children = &built[start..];
                let value = if matches!(source, NifCallBuildSource::Call(CallDocument::Tuple(_))) {
                    context.tuple(children)?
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
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| (pair[0], pair[1]))
                        .collect();
                    context.canonical_map(&pairs, nif_call_map_budget())?
                } else {
                    let (document, node) = source
                        .bounded()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    match document
                        .kind(node)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    {
                        Kind::Tuple { .. } => context.tuple(children)?,
                        Kind::Cons if children.len() == 2 => {
                            context.cons(children[0], children[1])?
                        }
                        Kind::Map { pair_count }
                            if pair_count
                                .checked_mul(2)
                                .is_some_and(|count| children.len() == count) =>
                        {
                            let pairs: Vec<_> = children
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|pair| (pair[0], pair[1]))
                                .collect();
                            context.canonical_map(&pairs, nif_call_map_budget())?
                        }
                        Kind::Fun(header) => match header.kind {
                            FunKind::External if children.is_empty() => context.external_fun(
                                header.module.clone(),
                                header.function.clone(),
                                header.arity,
                            )?,
                            FunKind::Local => context.local_fun(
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
                                children,
                            )?,
                            FunKind::External => {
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
                built.truncate(start);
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

/// One move-only destination-owned selected encoding.
#[must_use = "a selected encoding must enter the scheduler send transaction or be retired"]
pub struct EncodeRecipe {
    owned_roles: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
}

/// Inert custody of one exact destination-neutral selected encoding.
/// Owned roles and the original plan move intact; this grants no term scope.
#[doc(hidden)]
pub struct EncodeRecipeTransfer {
    owned_roles: Vec<OwnedTerm>,
    plan: dreamvm_term::PreparedTermBuildPlanTransfer,
}
impl EncodeRecipe {
    /// Move original recipe custody without constructing another owned term.
    #[doc(hidden)]
    pub fn into_transfer(self) -> EncodeRecipeTransfer {
        let Self { owned_roles, plan } = self;
        EncodeRecipeTransfer {
            owned_roles,
            plan: plan.into_transfer(),
        }
    }
}
impl EncodeRecipeTransfer {
    /// Rejoin the original recipe for its canonical destination build consumer.
    #[doc(hidden)]
    pub fn restore(self) -> EncodeRecipe {
        let Self { owned_roles, plan } = self;
        EncodeRecipe {
            owned_roles,
            plan: plan.restore(),
        }
    }
}
#[doc(hidden)]
pub trait InertTransfer: Sized {
    type Transfer;

    fn into_transfer(self) -> Self::Transfer;
    fn restore(transfer: Self::Transfer) -> Self;
}

#[doc(hidden)]
pub struct InertCohortForward<T: InertTransfer>(Vec<T::Transfer>);

#[doc(hidden)]
pub struct InertCohortTransfer<T: InertTransfer>(Vec<T::Transfer>);

#[doc(hidden)]
pub struct InertCohortInverse<T>(Vec<T>);

impl<T> InertCohortInverse<T> {
    #[doc(hidden)]
    pub fn as_ptr(&self) -> *const T {
        self.0.as_ptr()
    }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T: InertTransfer> InertCohortForward<T> {
    /// Admit conversion storage while every original item remains in place.
    ///
    /// # Errors
    /// Returns capacity refusal without consuming any item.
    #[doc(hidden)]
    pub fn prepare(original: &Vec<T>) -> Result<Self, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(original.capacity())?;
        Ok(Self(values))
    }

    /// Move original items and retain the same empty source allocation.
    #[doc(hidden)]
    pub fn withdraw(self, mut original: Vec<T>) -> (InertCohortTransfer<T>, InertCohortInverse<T>) {
        let Self(mut values) = self;
        assert!(values.is_empty() && values.capacity() >= original.len());
        for item in original.drain(..) {
            values.push(item.into_transfer());
        }
        (InertCohortTransfer(values), InertCohortInverse(original))
    }
}

impl<T: InertTransfer> InertCohortTransfer<T> {
    /// Admit empty destination storage before complete owner installation.
    ///
    /// # Errors
    /// Returns capacity refusal with the complete flight unchanged.
    #[doc(hidden)]
    pub fn prepare_restore(
        &self,
    ) -> Result<InertCohortInverse<T>, std::collections::TryReserveError> {
        let mut values = Vec::new();
        values.try_reserve_exact(self.0.capacity())?;
        Ok(InertCohortInverse(values))
    }

    /// Restore exact original item order into preadmitted or original storage.
    #[doc(hidden)]
    pub fn restore(self, storage: InertCohortInverse<T>) -> Vec<T> {
        let InertCohortInverse(mut values) = storage;
        assert!(values.is_empty() && values.capacity() >= self.0.len());
        for item in self.0 {
            values.push(T::restore(item));
        }
        values
    }
}

#[doc(hidden)]
pub type EncodeRecipeCohortForward = InertCohortForward<EncodeRecipe>;

#[doc(hidden)]
pub type EncodeRecipeCohortTransfer = InertCohortTransfer<EncodeRecipe>;

#[doc(hidden)]
pub type EncodeRecipeCohortInverse = InertCohortInverse<EncodeRecipe>;

impl InertTransfer for EncodeRecipe {
    type Transfer = EncodeRecipeTransfer;

    fn into_transfer(self) -> Self::Transfer {
        EncodeRecipe::into_transfer(self)
    }

    fn restore(transfer: Self::Transfer) -> Self {
        transfer.restore()
    }
}

/// One Send-safe typed source for a selected off-thread encoding.
///
/// [`PreparedTermBuildPlan`] is deliberately scheduler-thread-bound. Public
/// async and blocking import wrappers therefore move their Rust values through
/// this purpose-specific carrier and seal the ordinary
/// [`EncodeRecipe`] only after the destination scheduler admits the
/// request. The source remains exact through any encoding rejection.
#[must_use = "a selected encoding source must enter the scheduler or be retired"]
pub struct EncodeSource {
    source: Box<dyn EncodeSourceValue>,
}

trait EncodeSourceValue: Send {
    fn prepare(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<EncodeRecipe, EncodeBorrowFailure>;

    fn seal(
        self: Box<Self>,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<EncodeRecipe, EncodeSourceFailure>;
}

struct TypedEncodeSource<T>(T);

impl<T> EncodeSourceValue for TypedEncodeSource<T>
where
    T: Encode + Send + 'static,
{
    fn prepare(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<EncodeRecipe, EncodeBorrowFailure> {
        EncodeRecipe::try_from_borrowed_in(&self.0, identity_domain)
    }

    fn seal(
        self: Box<Self>,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<EncodeRecipe, EncodeSourceFailure> {
        let source = self.0;
        match EncodeRecipe::try_from_borrowed_in_optional_domain(&source, identity_domain) {
            Ok(recipe) => {
                drop(source);
                Ok(recipe)
            }
            Err(failure) => Err(EncodeSourceFailure {
                source: Box::new(source),
                failure,
            }),
        }
    }
}

impl std::fmt::Debug for EncodeSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncodeSource")
            .finish_non_exhaustive()
    }
}

impl EncodeSource {
    /// Retain one typed Rust value for encoding by its destination scheduler.
    pub fn from_owned<T>(source: T) -> Self
    where
        T: Encode + Send + 'static,
    {
        Self {
            source: Box::new(TypedEncodeSource(source)),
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
    ) -> Result<EncodeRecipe, EncodeBorrowFailure> {
        self.source.prepare(identity_domain)
    }

    /// Seal this source into the scheduler-local semantic build recipe.
    #[doc(hidden)]
    pub fn seal(self) -> Result<EncodeRecipe, EncodeSourceFailure> {
        self.source.seal(None)
    }

    /// Seal a typed source for its receiving VM.
    /// Foreign local identities become external values without transferring authority.
    #[doc(hidden)]
    pub fn seal_in(
        self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<EncodeRecipe, EncodeSourceFailure> {
        self.source.seal(Some(identity_domain))
    }
}

/// A rejected off-thread encoding retaining the exact typed Rust source and
/// every canonical role formed before rejection.
#[must_use = "the typed source and formed roles must be retired"]
pub struct EncodeSourceFailure {
    source: Box<dyn std::any::Any + Send>,
    failure: EncodeBorrowFailure,
}

impl std::fmt::Debug for EncodeSourceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncodeSourceFailure")
            .field("source_type", &self.source.as_ref().type_id())
            .finish()
    }
}

impl EncodeSourceFailure {
    /// Recover the exact typed source and every role formed by the rejected
    /// scheduler-local seal.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Box<dyn std::any::Any + Send>, EncodeBorrowFailure) {
        (self.source, self.failure)
    }
}

impl std::fmt::Debug for EncodeRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncodeRecipe")
            .field("owned_role_count", &self.owned_roles.len())
            .finish_non_exhaustive()
    }
}

impl EncodeRecipe {
    /// Encode a borrowed Rust value without transferring its source authority.
    ///
    /// The source remains with its caller while fresh owned roles and a
    /// destination-neutral plan are prepared. An external process call can
    /// move the existing inert recipe transfer into scheduler ingress; the
    /// destination still supplies its original heap scope and complete roots.
    /// Rejection returns every shared role formed by the failed attempt.
    #[doc(hidden)]
    pub fn try_from_borrowed<T: Encode + ?Sized>(value: &T) -> Result<Self, EncodeBorrowFailure> {
        Self::try_from_borrowed_in_optional_domain(value, None)
    }

    /// Encode a typed value for its receiving VM, preserving owned graph scope.
    #[doc(hidden)]
    pub fn try_from_borrowed_in<T: Encode + ?Sized>(
        value: &T,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, EncodeBorrowFailure> {
        Self::try_from_borrowed_in_optional_domain(value, Some(identity_domain))
    }

    fn try_from_borrowed_in_optional_domain<T: Encode + ?Sized>(
        value: &T,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<Self, EncodeBorrowFailure> {
        let role_count = value.owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(EncodeBorrowFailure::new(
                owned_roles,
                Some(EncodeRejection::Storage),
                None,
            ));
        }
        let plan = catch_unwind(AssertUnwindSafe(|| {
            Self::build_borrowed_plan(value, role_count, &mut owned_roles, identity_domain)
        }));
        match plan {
            Err(incident) => Err(EncodeBorrowFailure::new(owned_roles, None, Some(incident))),
            Ok(plan) => match plan {
                Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
                Ok(_) => Err(EncodeBorrowFailure::new(
                    owned_roles,
                    Some(EncodeRejection::RoleArity),
                    None,
                )),
                Err(rejection) => Err(EncodeBorrowFailure::new(
                    owned_roles,
                    Some(EncodeRejection::Plan(rejection)),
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
    pub fn try_from_owned<T: Encode>(value: T) -> Result<Self, EncodeFailure<T>> {
        Self::try_from_owned_in_optional_domain(value, None)
    }

    /// Encode an owned typed value for its receiving VM.
    #[doc(hidden)]
    pub fn try_from_owned_in<T: Encode>(
        value: T,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, EncodeFailure<T>> {
        Self::try_from_owned_in_optional_domain(value, Some(identity_domain))
    }

    fn try_from_owned_in_optional_domain<T: Encode>(
        value: T,
        identity_domain: Option<&VmIdentityDomain>,
    ) -> Result<Self, EncodeFailure<T>> {
        let role_count = value.owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(EncodeFailure {
                source: value,
                owned_roles,
                rejection: EncodeRejection::Storage,
            });
        }
        match Self::build_borrowed_plan(&value, role_count, &mut owned_roles, identity_domain) {
            Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
            Ok(_) => Err(EncodeFailure {
                source: value,
                owned_roles,
                rejection: EncodeRejection::RoleArity,
            }),
            Err(rejection) => Err(EncodeFailure {
                source: value,
                owned_roles,
                rejection: EncodeRejection::Plan(rejection),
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
            let mut context = EncodeContext {
                builder,
                roots,
                owned_roles,
                identity_domain,
            };
            let root = value.encode(&mut context)?;
            context.builder.select_result(root)
        })
    }

    /// Consume into exact owned roles and the enclosing semantic plan.
    pub fn into_parts(self) -> (Vec<OwnedTerm>, PreparedTermBuildPlan) {
        (self.owned_roles, self.plan)
    }
}

/// Why a selected recipe could not be sealed.
#[derive(Clone, Debug)]
pub enum EncodeRejection {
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
pub struct EncodeBorrowFailure {
    owned_roles: Option<Vec<OwnedTerm>>,
    rejection: Option<EncodeRejection>,
    incident: Option<EncodePanic>,
}

/// Panic caught while a borrowed selected encoder still owns every fresh role.
#[doc(hidden)]
pub type EncodePanic = Box<dyn Any + Send + 'static>;

impl EncodeBorrowFailure {
    fn new(
        owned_roles: Vec<OwnedTerm>,
        rejection: Option<EncodeRejection>,
        incident: Option<EncodePanic>,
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
    pub fn into_parts(mut self) -> (Vec<OwnedTerm>, Option<EncodeRejection>, Option<EncodePanic>) {
        (
            self.owned_roles
                .take()
                .expect("a borrowed encode failure retains its fresh roles"),
            self.rejection.take(),
            self.incident.take(),
        )
    }
}

impl Drop for EncodeBorrowFailure {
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

pub(crate) fn contain_selected_encode_panic(incident: EncodePanic) {
    if let Err(replacement) = catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

/// Failed selected encoding retaining its exact Rust source and shared roles.
#[must_use = "the source and retained owned roles must be recovered or retired"]
pub struct EncodeFailure<T> {
    /// Exact input value.
    pub source: T,
    /// Shared immutable roles formed before the rejection.
    pub owned_roles: Vec<OwnedTerm>,
    /// Typed rejection.
    pub rejection: EncodeRejection,
}

impl Encode for OwnedTerm {
    fn owned_role_count(&self) -> usize {
        1
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.owned_role(self.clone())
    }
}

impl Encode for bool {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(Atom::known(if *self { "true" } else { "false" }))
    }
}

impl Encode for () {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.tuple(&[])
    }
}

macro_rules! impl_signed_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode<'build>(
                &self,
                context: &mut EncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.signed(*self as i64)
            }
        }
    )*};
}

macro_rules! impl_unsigned_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode<'build>(
                &self,
                context: &mut EncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.unsigned(*self as u64)
            }
        }
    )*};
}

impl_signed_encode!(i8, i16, i32, i64, isize);
impl_unsigned_encode!(u8, u16, u32, u64, usize);

impl Encode for i128 {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for u128 {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for BigInt {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(self.clone())
    }
}

impl Encode for f64 {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(*self)
    }
}

impl Encode for f32 {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(f64::from(*self))
    }
}

impl Encode for Atom {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(self.clone())
    }
}

impl Encode for Pid {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.pid(self.clone())
    }
}

impl Encode for Ref {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.reference(self.clone())
    }
}

impl Encode for Port {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.port(self.clone())
    }
}

impl Encode for Bytes {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.0.clone())
    }
}

impl Encode for str {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.as_bytes().to_vec())
    }
}

impl Encode for String {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.as_str().encode(context)
    }
}

impl<T: Encode> Encode for Option<T> {
    fn owned_role_count(&self) -> usize {
        self.as_ref().map_or(0, Encode::owned_role_count)
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Some(value) => value.encode(context),
            None => context.atom(Atom::known("nil")),
        }
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn owned_role_count(&self) -> usize {
        self.iter().fold(0usize, |total, value| {
            total.saturating_add(value.owned_role_count())
        })
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut tail = context.nil()?;
        for value in self.iter().rev() {
            let head = value.encode(context)?;
            tail = context.cons(head, tail)?;
        }
        Ok(tail)
    }
}

impl<K: Encode, V: Encode, S> Encode for std::collections::HashMap<K, V, S> {
    fn owned_role_count(&self) -> usize {
        self.iter().fold(0usize, |total, (key, value)| {
            total
                .saturating_add(key.owned_role_count())
                .saturating_add(value.owned_role_count())
        })
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(self.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (key, value) in self {
            let key = key.encode(context)?;
            let value = value.encode(context)?;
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
            fn owned_role_count(&self) -> usize {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                0usize $(.saturating_add($name.owned_role_count()))+
            }

            fn encode<'build>(
                &self,
                context: &mut EncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                let fields = [$($name.encode(context)?,)+];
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
