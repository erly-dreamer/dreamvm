//! Destination-aware, stack-safe movement between VM identity domains.

use std::collections::HashMap;
use std::fmt;

use crate::{
    AtomIndex, ExternalNodeLease, FunClosure, MagicPayload, MagicReferenceSaveError, NativeRecord,
    OffHeapScope, OffHeapTerm, Pid, Port, Ref, ReprOwned, ReprView, Term, VmIdentityDomain,
};

/// A term could not be admitted to a destination VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermTransferError {
    /// The destination VM has completed final teardown.
    DestinationTerminal,
    /// An Internal identity belongs to a non-distributed source VM and has no
    /// portable node incarnation.
    NonPortableSource,
    /// Two distinct source map keys became equal after transfer.
    ///
    /// OTP rejects duplicate keys while decoding `MAP_EXT`; cross-VM transfer
    /// follows that same destination-admission contract instead of silently
    /// discarding one value.
    DuplicateMapKey,
    /// The exact persistent magic-reference preparation census could not be
    /// reserved before the owned input was consumed.
    ///
    /// This is deliberately narrower than a general transfer-allocation
    /// guarantee. The existing work/value/map scratch remains the process
    /// allocator-abort boundary.
    MagicReferencePreparationStorage,
    /// A magic payload could not publish its weak source-VM recovery entry.
    ///
    /// Publication starts only after all non-save destination validation has
    /// completed and follows exact traversal order. If a later hook fails, no
    /// destination term is returned, but earlier successful publications may
    /// remain. The current native-resource entries are idempotent, weak, and
    /// non-owning, and expire when the source allocation does.
    MagicReferenceSave(MagicReferenceSaveError),
}

impl fmt::Display for TermTransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationTerminal => f.write_str("the destination VM is terminal"),
            Self::NonPortableSource => {
                f.write_str("a non-distributed VM identity cannot cross VM boundaries")
            }
            Self::DuplicateMapKey => f.write_str("two map keys become equal in the destination VM"),
            Self::MagicReferencePreparationStorage => {
                f.write_str("could not reserve magic-reference transfer preparation storage")
            }
            Self::MagicReferenceSave(error) => write!(f, "could not save magic reference: {error}"),
        }
    }
}

impl std::error::Error for TermTransferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MagicReferenceSave(error) => Some(error),
            _ => None,
        }
    }
}

enum Work {
    Visit(Term),
    FinishTuple(usize),
    FinishCons,
    FinishMap(usize),
    FinishFun {
        closure: FunClosure,
        env_len: usize,
    },
    FinishRecord {
        module: AtomIndex,
        name: AtomIndex,
        is_exported: bool,
        fields: Vec<AtomIndex>,
    },
}

/// Payload scheduled for stripping at a VM boundary.
///
/// A hostile payload destructor must not unwind out of transfer after the
/// ordinary reference identity was already rebuilt. Forgetting a caught panic
/// payload follows the same non-unwinding terminal law used by detached owner
/// retirement.
struct ContainedMagicPayload(Option<MagicPayload>);

impl ContainedMagicPayload {
    fn new(payload: MagicPayload) -> Self {
        Self(Some(payload))
    }

    fn get(&self) -> &MagicPayload {
        self.0
            .as_ref()
            .expect("a live magic payload remains present")
    }
}

impl Drop for ContainedMagicPayload {
    fn drop(&mut self) {
        let Some(payload) = self.0.take() else {
            return;
        };
        if let Err(panic_payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
        {
            core::mem::forget(panic_payload);
        }
    }
}

/// An owned transfer root whose terminal destruction cannot unwind.
///
/// The guard covers the input while borrowed validation runs and the complete
/// rebuilt candidate while deferred magic-reference saves publish. The magic
/// census separately keeps every magic payload nonfinal until this guard has
/// retired the term graph.
struct ContainedTransferTerm(Option<Term>);

impl ContainedTransferTerm {
    fn new(term: Term) -> Self {
        Self(Some(term))
    }

    fn get(&self) -> &Term {
        self.0
            .as_ref()
            .expect("a live transfer term remains present")
    }

    fn into_inner(mut self) -> Term {
        self.0.take().expect("a live transfer term remains present")
    }
}

impl Drop for ContainedTransferTerm {
    fn drop(&mut self) {
        let Some(term) = self.0.take() else {
            return;
        };
        let mut work = vec![term];
        while let Some(term) = work.pop() {
            if let Some(payload) = term.magic_payload().cloned() {
                let payload = ContainedMagicPayload::new(payload);
                let owned = term.into_repr_owned();
                drop_contained(owned);
                drop(payload);
                continue;
            }
            let compound = matches!(
                term.view(),
                ReprView::Tuple(_)
                    | ReprView::Cons(_, _)
                    | ReprView::Map(_)
                    | ReprView::HamtMap(_)
                    | ReprView::Fun(_)
                    | ReprView::NativeRecord(_)
            );
            if !compound {
                // Leaf conversion can itself clone or materialize storage and
                // then final-drop the original backing owner. Keep that whole
                // operation inside the containment boundary.
                drop_contained(term);
                continue;
            }
            match term.into_repr_owned() {
                ReprOwned::Tuple(elements) => work.extend(elements),
                ReprOwned::Cons(head, tail) => {
                    work.push(head);
                    work.push(tail);
                }
                ReprOwned::Map(map) => {
                    for (key, value) in map.into_vec() {
                        work.push(key);
                        work.push(value);
                    }
                }
                ReprOwned::HamtMap(map) => {
                    for (key, value) in map {
                        work.push(key);
                        work.push(value);
                    }
                }
                ReprOwned::Fun(mut closure) => work.append(&mut closure.env),
                ReprOwned::NativeRecord(record) => {
                    work.extend(record.fields.into_iter().map(|(_, value)| value));
                }
                _ => unreachable!("borrowed compound classification stays exact"),
            }
        }
    }
}

fn drop_contained<T>(value: T) {
    if let Err(panic_payload) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
    {
        core::mem::forget(panic_payload);
    }
}

fn retire_terms_contained(terms: impl IntoIterator<Item = Term>) {
    for term in terms {
        drop(ContainedTransferTerm::new(term));
    }
}

struct ContainedTransferBuild {
    work: Vec<Work>,
    values: Vec<Term>,
}

impl ContainedTransferBuild {
    fn new(root: Term) -> Self {
        Self {
            work: vec![Work::Visit(root)],
            values: Vec::new(),
        }
    }
}

impl Drop for ContainedTransferBuild {
    fn drop(&mut self) {
        retire_terms_contained(self.values.drain(..));
        for step in self.work.drain(..) {
            match step {
                Work::Visit(term) => drop(ContainedTransferTerm::new(term)),
                Work::FinishFun { closure, .. } => {
                    retire_terms_contained(closure.env);
                }
                Work::FinishTuple(_)
                | Work::FinishCons
                | Work::FinishMap(_)
                | Work::FinishRecord { .. } => {}
            }
        }
    }
}

struct TransferContext<'a> {
    destination: &'a VmIdentityDomain,
    source_leases: HashMap<usize, ExternalNodeLease>,
    magic: Vec<PreparedMagic>,
    next_magic: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMagicDisposition {
    Preserve,
    StripForeignInternal,
    StripExternal,
}

struct PreparedMagic {
    reference: Ref,
    payload: ContainedMagicPayload,
    disposition: PreparedMagicDisposition,
}

#[derive(Clone, Copy)]
struct TransferPreflight {
    changed: bool,
    magic_count: usize,
}

#[cfg(test)]
thread_local! {
    static FAIL_MAGIC_PREPARATION_RESERVE: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn arm_magic_preparation_reserve_failure() {
    FAIL_MAGIC_PREPARATION_RESERVE.with(|armed| armed.set(true));
}

#[cfg(test)]
thread_local! {
    static FAIL_NEW_FUN_CREATOR: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn arm_new_fun_creator_failure() {
    FAIL_NEW_FUN_CREATOR.with(|armed| armed.set(true));
}

fn push_borrowed_children<'a>(term: &'a Term, work: &mut Vec<&'a Term>) {
    match term.view() {
        ReprView::Tuple(elements) => work.extend(elements.iter().rev()),
        ReprView::Cons(head, tail) => {
            work.push(tail);
            work.push(head);
        }
        ReprView::Map(map) => {
            for (key, value) in map.iter().rev() {
                work.push(value);
                work.push(key);
            }
        }
        ReprView::HamtMap(map) => {
            // `imbl::HashMap::Drain` visits the reverse of borrowed `Iter`.
            // Pushing borrowed iteration forward onto this LIFO therefore
            // matches the consuming traversal without a temporary snapshot.
            for (key, value) in map.iter() {
                work.push(value);
                work.push(key);
            }
        }
        ReprView::Fun(closure) => work.extend(closure.env.iter().rev()),
        ReprView::NativeRecord(record) => {
            work.extend(record.fields.iter().rev().map(|(_, value)| value));
        }
        _ => {}
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_TRANSFERRED_MAP_VALIDATION: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn arm_transferred_map_validation_failure() {
    FAIL_TRANSFERRED_MAP_VALIDATION.with(|armed| armed.set(true));
}

fn transferred_map(mut pairs: Vec<(Term, Term)>) -> Result<Term, TermTransferError> {
    // Crossing a VM is a destination admission boundary equivalent to decoding
    // `MAP_EXT`, not an in-place mutation of the source map. Re-establish
    // canonical key order for both flat and HAMT inputs. Distinct
    // provenance-bearing keys can become equal after foreign Internal
    // identities are externalized; OTP's ETF decoder rejects duplicate map
    // keys, so do not let a HAMT insertion silently choose one value.
    #[cfg(test)]
    if FAIL_TRANSFERRED_MAP_VALIDATION.with(|armed| armed.replace(false)) {
        retire_terms_contained(pairs.into_iter().flat_map(|(key, value)| [key, value]));
        return Err(TermTransferError::DuplicateMapKey);
    }
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
    if pairs
        .windows(2)
        .any(|adjacent| adjacent[0].0 == adjacent[1].0)
    {
        retire_terms_contained(pairs.into_iter().flat_map(|(key, value)| [key, value]));
        return Err(TermTransferError::DuplicateMapKey);
    }
    Ok(Term::map_from_sorted_unchecked(pairs))
}

impl TransferContext<'_> {
    fn source_lease(
        &mut self,
        source: &VmIdentityDomain,
    ) -> Result<ExternalNodeLease, TermTransferError> {
        let key = source.identity();
        if let Some(lease) = self.source_leases.get(&key) {
            return Ok(lease.clone());
        }
        let (_, lease) = source
            .portable_identity()
            .ok_or(TermTransferError::NonPortableSource)?;
        self.source_leases.insert(key, lease.clone());
        Ok(lease)
    }

    fn pid(&mut self, pid: Pid) -> Result<Pid, TermTransferError> {
        let Some(source) = pid.internal_domain() else {
            return Ok(pid);
        };
        if source.same_vm(self.destination) {
            return Ok(pid);
        }
        let lease = self.source_lease(source)?;
        Ok(pid.into_externalized_with(lease))
    }

    fn new_fun_creator(&self) -> Result<Pid, TermTransferError> {
        #[cfg(test)]
        if FAIL_NEW_FUN_CREATOR.with(|armed| armed.replace(false)) {
            return Err(TermTransferError::DestinationTerminal);
        }
        self.destination
            .mint_pid(0, 0)
            .map_err(|_| TermTransferError::DestinationTerminal)
    }

    fn needs_transfer(
        &mut self,
        source: Option<&VmIdentityDomain>,
    ) -> Result<bool, TermTransferError> {
        let Some(source) = source else {
            return Ok(false);
        };
        if source.same_vm(self.destination) {
            return Ok(false);
        }
        self.source_lease(source)?;
        Ok(true)
    }

    fn port(&mut self, port: Port) -> Result<Port, TermTransferError> {
        let Some(source) = port.internal_domain() else {
            return Ok(port);
        };
        if source.same_vm(self.destination) {
            return Ok(port);
        }
        let lease = self.source_lease(source)?;
        Ok(port.into_externalized_with(lease))
    }

    fn reference(&mut self, reference: Ref) -> Result<Ref, TermTransferError> {
        let Some(source) = reference.internal_domain() else {
            return Ok(reference);
        };
        if source.same_vm(self.destination) {
            return Ok(reference);
        }
        let lease = self.source_lease(source)?;
        Ok(reference.into_externalized_with(lease))
    }

    fn reserve_magic_preparation(&mut self, count: usize) -> Result<(), TermTransferError> {
        if count == 0 {
            return Ok(());
        }
        #[cfg(test)]
        if FAIL_MAGIC_PREPARATION_RESERVE.with(|armed| armed.replace(false)) {
            return Err(TermTransferError::MagicReferencePreparationStorage);
        }
        self.magic
            .try_reserve_exact(count)
            .map_err(|_| TermTransferError::MagicReferencePreparationStorage)
    }

    fn prepare_magic(&mut self, reference: &Ref, payload: &MagicPayload) {
        let disposition = match reference.internal_domain() {
            Some(source) if source.same_vm(self.destination) => PreparedMagicDisposition::Preserve,
            Some(_) => PreparedMagicDisposition::StripForeignInternal,
            None => PreparedMagicDisposition::StripExternal,
        };
        assert!(
            self.magic.len() < self.magic.capacity(),
            "magic preparation must not grow beyond the exact reserved census"
        );
        self.magic.push(PreparedMagic {
            reference: reference.clone(),
            payload: ContainedMagicPayload::new(payload.clone()),
            disposition,
        });
    }

    fn rebuild_magic(&mut self, term: Term) -> Result<Term, TermTransferError> {
        let prepared = self
            .magic
            .get(self.next_magic)
            .expect("consuming traversal follows the preflight magic census");
        self.next_magic += 1;
        let source_payload = term
            .magic_payload()
            .expect("a prepared magic locus retains its payload");
        assert!(
            source_payload.same_shell(prepared.payload.get()),
            "consuming traversal must retain exact magic-payload locus order"
        );
        let ReprOwned::Ref(reference) = term.into_repr_owned() else {
            unreachable!("a magic payload retains its reference identity")
        };
        assert_eq!(
            reference, prepared.reference,
            "consuming traversal must retain exact magic-reference locus order"
        );
        match prepared.disposition {
            PreparedMagicDisposition::Preserve => Ok(Term::magic_reference(
                reference,
                prepared.payload.get().clone(),
            )),
            PreparedMagicDisposition::StripForeignInternal
            | PreparedMagicDisposition::StripExternal => {
                self.reference(reference).map(Term::reference)
            }
        }
    }

    fn publish_magic_saves(&self) -> Result<(), TermTransferError> {
        for prepared in &self.magic {
            if prepared.disposition == PreparedMagicDisposition::StripForeignInternal {
                prepared
                    .payload
                    .get()
                    .save_reference(&prepared.reference)
                    .map_err(TermTransferError::MagicReferenceSave)?;
            }
        }
        Ok(())
    }

    fn preflight(&mut self, root: &Term) -> Result<TransferPreflight, TermTransferError> {
        let mut preflight = TransferPreflight {
            changed: false,
            magic_count: 0,
        };
        let mut work = vec![root];
        while let Some(term) = work.pop() {
            if term.magic_payload().is_some() {
                let reference = term
                    .as_reference()
                    .expect("a magic payload retains its reference identity");
                preflight.magic_count = preflight
                    .magic_count
                    .checked_add(1)
                    .ok_or(TermTransferError::MagicReferencePreparationStorage)?;
                preflight.changed |= self.needs_transfer(reference.internal_domain())?
                    || reference.internal_domain().is_none();
                continue;
            }
            match term.view() {
                ReprView::Pid(pid) => {
                    preflight.changed |= self.needs_transfer(pid.internal_domain())?;
                }
                ReprView::Port(port) => {
                    preflight.changed |= self.needs_transfer(port.internal_domain())?;
                }
                ReprView::Ref(reference) => {
                    preflight.changed |= self.needs_transfer(reference.internal_domain())?;
                }
                ReprView::Fun(closure) => {
                    if let Some(creator) = closure.creator.as_ref() {
                        preflight.changed |= creator.local_parts(self.destination) != Some((0, 0));
                    }
                }
                _ => {}
            }
            push_borrowed_children(term, &mut work);
        }
        Ok(preflight)
    }

    fn prepare_magic_census(&mut self, root: &Term, expected: usize) {
        let mut work = vec![root];
        while let Some(term) = work.pop() {
            if let Some(payload) = term.magic_payload() {
                let reference = term
                    .as_reference()
                    .expect("a magic payload retains its reference identity");
                self.prepare_magic(reference, payload);
                continue;
            }
            push_borrowed_children(term, &mut work);
        }
        assert_eq!(
            self.magic.len(),
            expected,
            "magic preparation must fill the exact preflight census"
        );
    }
}

/// Prepare a term for admission to `destination`.
///
/// Same-VM Internal identities and all External identities retain their
/// provenance. Same-VM magic references retain their exact opaque payload,
/// even when another locus forces a rebuild. Foreign Internal magic references
/// publish their optional weak source-recovery association after the complete
/// candidate validates, then enter the destination as ordinary External
/// references. Payload-bearing External shells are stripped without recovery
/// or reclassification. Every other foreign Internal identity is projected
/// once per source domain through one atomic wire+lease snapshot and rebuilt as
/// External. A local fun is the exception: OTP discards its wire creator, so
/// destination admission replaces that field with the destination VM's
/// init-pid anchor. The explicit worklist covers every compound position
/// without Rust recursion.
///
/// A borrowed preflight avoids rebuilding an unchanged value and returns the
/// owned input root verbatim. When conversion is needed, one consuming
/// iterative pass rebuilds the value in time linear in visited term
/// occurrences. Shared compound subtrees are visited once per occurrence, not
/// once per distinct allocation. The magic payload census has one narrow typed
/// reserve failure; existing general work, value, map, and fun scratch remains
/// the process allocator-abort boundary.
fn transfer_term_to_vm(
    term: Term,
    destination: &VmIdentityDomain,
) -> Result<Term, TermTransferError> {
    let mut context = TransferContext {
        destination,
        source_leases: HashMap::new(),
        magic: Vec::new(),
        next_magic: 0,
    };
    // Declared after `context`, so an error retires the input while every
    // prepared payload clone is still live, then retires those clones under
    // their individual containment guards.
    let input = ContainedTransferTerm::new(term);
    if !destination.accepts_local_identity() {
        return Err(TermTransferError::DestinationTerminal);
    }
    let preflight = context.preflight(input.get())?;
    if !preflight.changed {
        return Ok(input.into_inner());
    }
    context.reserve_magic_preparation(preflight.magic_count)?;
    context.prepare_magic_census(input.get(), preflight.magic_count);

    let mut build = ContainedTransferBuild::new(input.into_inner());

    while let Some(step) = build.work.pop() {
        match step {
            Work::Visit(term) => {
                if term.magic_payload().is_some() {
                    build.values.push(context.rebuild_magic(term)?);
                    continue;
                }
                if matches!(
                    term.view(),
                    ReprView::Int(_)
                        | ReprView::BigInt(_)
                        | ReprView::Float(_)
                        | ReprView::Atom(_)
                        | ReprView::Resource(_)
                        | ReprView::Nil
                        | ReprView::Binary(_)
                        | ReprView::BitBinary(_)
                        | ReprView::NonValue
                        | ReprView::MatchContext(_)
                ) {
                    build.values.push(term);
                    continue;
                }
                match term.into_repr_owned() {
                    ReprOwned::Pid(pid) => build.values.push(Term::pid(context.pid(pid)?)),
                    ReprOwned::Port(port) => build.values.push(Term::port(context.port(port)?)),
                    ReprOwned::Ref(reference) => {
                        let reference = context.reference(reference)?;
                        build.values.push(Term::reference(reference));
                    }
                    ReprOwned::Tuple(elements) => {
                        let len = elements.len();
                        build.work.push(Work::FinishTuple(len));
                        build
                            .work
                            .extend(elements.into_iter().rev().map(Work::Visit));
                    }
                    ReprOwned::Cons(head, tail) => {
                        build.work.push(Work::FinishCons);
                        build.work.push(Work::Visit(tail));
                        build.work.push(Work::Visit(head));
                    }
                    ReprOwned::Map(map) => {
                        let pairs = map.into_vec();
                        let len = pairs.len();
                        build.work.push(Work::FinishMap(len));
                        for (key, value) in pairs.into_iter().rev() {
                            build.work.push(Work::Visit(value));
                            build.work.push(Work::Visit(key));
                        }
                    }
                    ReprOwned::HamtMap(map) => {
                        let pairs: Vec<_> = map.into_iter().collect();
                        let len = pairs.len();
                        build.work.push(Work::FinishMap(len));
                        for (key, value) in pairs.into_iter().rev() {
                            build.work.push(Work::Visit(value));
                            build.work.push(Work::Visit(key));
                        }
                    }
                    ReprOwned::Fun(mut closure) => {
                        if closure.creator.is_some() {
                            match context.new_fun_creator() {
                                Ok(creator) => closure.creator = Some(creator),
                                Err(error) => {
                                    retire_terms_contained(std::mem::take(&mut closure.env));
                                    return Err(error);
                                }
                            }
                        }
                        let env = std::mem::take(&mut closure.env);
                        let env_len = env.len();
                        build.work.push(Work::FinishFun { closure, env_len });
                        build.work.extend(env.into_iter().rev().map(Work::Visit));
                    }
                    ReprOwned::NativeRecord(record) => {
                        let NativeRecord {
                            module,
                            name,
                            is_exported,
                            fields,
                        } = record;
                        let (field_names, field_values): (Vec<_>, Vec<_>) =
                            fields.into_iter().unzip();
                        build.work.push(Work::FinishRecord {
                            module,
                            name,
                            is_exported,
                            fields: field_names,
                        });
                        build
                            .work
                            .extend(field_values.into_iter().rev().map(Work::Visit));
                    }
                    leaf => build.values.push(Term::from_repr_owned(leaf)),
                }
            }
            Work::FinishTuple(len) => {
                let start = build.values.len() - len;
                let elements = build.values.drain(start..).collect();
                build.values.push(Term::tuple(elements));
            }
            Work::FinishCons => {
                let tail = build.values.pop().expect("cons tail");
                let head = build.values.pop().expect("cons head");
                build.values.push(Term::cons(head, tail));
            }
            Work::FinishMap(len) => {
                let start = build.values.len() - len * 2;
                let pairs: Vec<_> = {
                    let mut children = build.values.drain(start..);
                    (0..len)
                        .map(|_| {
                            (
                                children.next().expect("map key"),
                                children.next().expect("map value"),
                            )
                        })
                        .collect()
                };
                build.values.push(transferred_map(pairs)?);
            }
            Work::FinishFun {
                mut closure,
                env_len,
            } => {
                let start = build.values.len() - env_len;
                closure.env = build.values.drain(start..).collect();
                build.values.push(Term::fun(closure));
            }
            Work::FinishRecord {
                module,
                name,
                is_exported,
                fields,
            } => {
                let start = build.values.len() - fields.len();
                let field_values: Vec<_> = build.values.drain(start..).collect();
                build.values.push(Term::native_record(NativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: fields.into_iter().zip(field_values).collect(),
                }));
            }
        }
    }

    debug_assert_eq!(build.values.len(), 1);
    debug_assert!(build.work.is_empty());
    assert_eq!(
        context.next_magic,
        context.magic.len(),
        "consuming traversal must consume the exact magic census"
    );
    // No save hook runs until the candidate is complete. A later save failure
    // may leave earlier successful weak recovery publications in place, but
    // it returns no destination term and retires that candidate under
    // containment before the prepared payload guards.
    let candidate =
        ContainedTransferTerm::new(build.values.pop().expect("transfer produces one root"));
    context.publish_magic_saves()?;
    Ok(candidate.into_inner())
}

/// Prepare an already-detached term for admission to `destination`.
///
/// An unchanged graph keeps its exact off-heap root. A changed graph is rebuilt
/// while detached allocation is active and returned without a second full-tree
/// detach.
#[doc(hidden)]
pub fn transfer_off_heap_term_to_vm(
    term: OffHeapTerm,
    destination: &VmIdentityDomain,
) -> Result<OffHeapTerm, TermTransferError> {
    let _off_heap = OffHeapScope::enter();
    transfer_term_to_vm(term.into_term(), destination).map(OffHeapTerm::from_detached)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AtomIndex, ErasedResource, FunKind, MagicPayload, NativeRecord,
        NativeResourceAllocationLease, NativeResourceAllocationManifest, NativeResourceBinaryLease,
        NodeIdentityReservation, NodeName, ResourceRef, VmIdentityRuntimeOwner,
    };
    use std::any::Any;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    struct SaveTrackingMagic {
        saves: AtomicUsize,
    }

    fn track_magic_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        opaque
            .downcast_ref::<SaveTrackingMagic>()
            .expect("tracking payload type")
            .saves
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn reject_magic_save(
        _opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        Err(MagicReferenceSaveError::IdentityMismatch)
    }

    fn collide_magic_save(
        _opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        Err(MagicReferenceSaveError::IdentityCollision)
    }

    struct WeakSaveRegistry {
        saved: Mutex<Vec<Weak<()>>>,
    }

    struct WeakSaveMagic {
        registry: Arc<WeakSaveRegistry>,
        allocation: Arc<()>,
        saves: Arc<AtomicUsize>,
        rejection: Option<MagicReferenceSaveError>,
    }

    fn weak_magic_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        let payload = opaque
            .downcast_ref::<WeakSaveMagic>()
            .expect("weak-save payload type");
        payload.saves.fetch_add(1, Ordering::Relaxed);
        if let Some(error) = payload.rejection {
            return Err(error);
        }
        payload
            .registry
            .saved
            .lock()
            .unwrap()
            .push(Arc::downgrade(&payload.allocation));
        Ok(())
    }

    struct HostileMagic {
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    struct HostileMagicPanicPayload(Arc<AtomicUsize>);

    impl Drop for HostileMagicPanicPayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Drop for HostileMagic {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            std::panic::panic_any(HostileMagicPanicPayload(Arc::clone(
                &self.panic_payload_drops,
            )));
        }
    }

    struct PanickingResource {
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    impl ErasedResource for PanickingResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl Drop for PanickingResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            std::panic::panic_any(HostileMagicPanicPayload(Arc::clone(
                &self.panic_payload_drops,
            )));
        }
    }

    struct PanickingNativeBinary {
        bytes: Box<[u8]>,
        reference: Ref,
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    impl NativeResourceAllocationManifest for PanickingNativeBinary {
        fn reference(&self) -> &Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl Drop for PanickingNativeBinary {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            std::panic::panic_any(HostileMagicPanicPayload(Arc::clone(
                &self.panic_payload_drops,
            )));
        }
    }

    fn panicking_native_binary(
        drops: &Arc<AtomicUsize>,
        panic_payload_drops: &Arc<AtomicUsize>,
    ) -> Term {
        let allocation =
            NativeResourceAllocationLease::from_manifest(Arc::new(PanickingNativeBinary {
                bytes: vec![0x51; 1_024].into_boxed_slice(),
                reference: external_ref("peer@candidate-native.test", 1, 74),
                drops: Arc::clone(drops),
                panic_payload_drops: Arc::clone(panic_payload_drops),
            }));
        let lease = NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<PanickingNativeBinary>()
                .expect("panicking native binary manifest")
                .bytes
        });
        Term::native_resource_binary(lease)
    }

    fn hostile_magic(
        reference: Ref,
        drops: &Arc<AtomicUsize>,
        panic_payload_drops: &Arc<AtomicUsize>,
    ) -> Term {
        Term::magic_reference(
            reference,
            MagicPayload::new(Arc::new(HostileMagic {
                drops: Arc::clone(drops),
                panic_payload_drops: Arc::clone(panic_payload_drops),
            })),
        )
    }

    fn tracked_magic(
        source: &VmIdentityDomain,
        counter: u64,
        payload: Arc<SaveTrackingMagic>,
        hook: fn(&Arc<dyn Any + Send + Sync>, &Ref) -> Result<(), MagicReferenceSaveError>,
    ) -> Term {
        Term::magic_reference(
            source
                .mint_magic_ref(crate::magic_ref_counter_words(counter))
                .unwrap(),
            MagicPayload::with_save_hook(payload, hook),
        )
    }

    fn activate(domain: &VmIdentityDomain, name: &str, creation: u32) {
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(NodeName::parse(name).unwrap(), creation).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(erly_symbols::Atom::known(name), 0, 0)
    }

    fn external_ref(name: &str, creation: u32, counter: u64) -> Ref {
        Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known(name),
                creation,
                &crate::magic_ref_counter_words(counter),
            )
            .unwrap(),
        )
    }

    fn assert_external(term: &Term, source: &VmIdentityDomain) {
        match term.view() {
            ReprView::Pid(pid) => assert_eq!(pid.local_parts(source), None),
            ReprView::Port(port) => assert_eq!(port.local_parts(source), None),
            ReprView::Ref(reference) => assert_eq!(reference.local_parts(source), None),
            other => panic!("expected identity, got {other:?}"),
        }
    }

    fn transfer(term: &Term, destination: &VmIdentityDomain) -> Result<Term, TermTransferError> {
        transfer_off_heap_term_to_vm(OffHeapTerm::detach(term), destination)
            .map(OffHeapTerm::into_term)
    }

    #[test]
    fn same_vm_preserves_internal_and_nonportable_cross_vm_rejects() {
        let source = VmIdentityDomain::new();
        let pid = source.mint_pid(1, 0).unwrap();
        let term = Term::tuple(vec![Term::binary(vec![7; 4096]), Term::pid(pid)]);
        let same_input = OffHeapTerm::detach(&term);
        let same_word = same_input.as_term().raw_word();
        let same = transfer_off_heap_term_to_vm(same_input, &source)
            .unwrap()
            .into_term();
        assert_eq!(same, term);
        assert_eq!(same.raw_word(), same_word);

        let destination = VmIdentityDomain::new();
        assert_eq!(
            transfer(&term, &destination),
            Err(TermTransferError::NonPortableSource)
        );
    }

    #[test]
    fn same_vm_magic_keeps_the_exact_root_and_payload_without_saving() {
        let vm = VmIdentityDomain::new();
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let reference = vm
            .mint_magic_ref(crate::magic_ref_counter_words(17))
            .unwrap();
        let term = Term::magic_reference(
            reference,
            MagicPayload::with_save_hook(Arc::clone(&payload), track_magic_save),
        );
        let input = OffHeapTerm::detach(&term);
        let raw = input.as_term().raw_word();

        let moved = transfer_off_heap_term_to_vm(input, &vm)
            .unwrap()
            .into_term();
        assert_eq!(moved.raw_word(), raw);
        let moved_payload = moved
            .magic_payload()
            .and_then(|payload| payload.downcast_arc::<SaveTrackingMagic>())
            .expect("same-VM magic payload");
        assert!(Arc::ptr_eq(&moved_payload, &payload));
        assert_eq!(payload.saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn mixed_rebuild_preserves_destination_magic_and_strips_foreign_magic() {
        let destination = VmIdentityDomain::new();
        let local_payload = Arc::new(29_u64);
        let local_reference = destination
            .mint_magic_ref(crate::magic_ref_counter_words(29))
            .unwrap();

        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "foreign@magic-mixed.test", 1);
        let foreign_reference = source
            .mint_magic_ref(crate::magic_ref_counter_words(30))
            .unwrap();
        let foreign_payload = Arc::new(30_u64);
        let graph = Term::tuple(vec![
            Term::magic_reference(
                local_reference,
                MagicPayload::new(Arc::clone(&local_payload)),
            ),
            Term::magic_reference(
                foreign_reference,
                MagicPayload::new(Arc::clone(&foreign_payload)),
            ),
        ]);

        let moved = transfer_term_to_vm(graph, &destination).unwrap();
        let ReprView::Tuple(elements) = moved.view() else {
            panic!("tuple")
        };
        let kept = elements[0]
            .magic_payload()
            .and_then(|payload| payload.downcast_arc::<u64>())
            .expect("destination-local payload survives sibling rebuild");
        assert!(Arc::ptr_eq(&kept, &local_payload));
        assert!(elements[1].magic_payload().is_none());
        assert_external(&elements[1], &source);
    }

    #[test]
    fn external_magic_shell_strips_without_invoking_its_save_hook() {
        let reference = Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("peer@external-magic.test"),
                3,
                &[7, 1 << 17, 0],
            )
            .unwrap(),
        );
        let expected = reference.to_erly();
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let term = Term::magic_reference(
            reference,
            MagicPayload::with_save_hook(Arc::clone(&payload), track_magic_save),
        );

        let moved = transfer_term_to_vm(term, &VmIdentityDomain::new()).unwrap();
        assert!(moved.magic_payload().is_none());
        assert_eq!(moved.as_reference().unwrap().to_erly(), expected);
        assert_eq!(payload.saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn preflight_rejection_does_not_publish_a_magic_recovery_entry() {
        let magic_source = VmIdentityDomain::new();
        let _magic_owner = VmIdentityRuntimeOwner::new(magic_source.clone());
        activate(&magic_source, "magic@preflight.test", 1);
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let magic = Term::magic_reference(
            magic_source
                .mint_magic_ref(crate::magic_ref_counter_words(41))
                .unwrap(),
            MagicPayload::with_save_hook(Arc::clone(&payload), track_magic_save),
        );
        let nonportable = VmIdentityDomain::new();
        let pid = Term::pid(nonportable.mint_pid(1, 0).unwrap());
        // Borrowed preflight and the consuming pass both visit tuple elements
        // in source order. This visits a valid foreign MagicRef before the
        // later nonportable pid without publishing its save hook.
        let graph = Term::tuple(vec![magic, pid]);

        assert_eq!(
            transfer_term_to_vm(graph, &VmIdentityDomain::new()),
            Err(TermTransferError::NonPortableSource)
        );
        assert_eq!(payload.saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn foreign_magic_save_failure_is_typed_and_publishes_no_value() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@save-error.test", 1);
        let term = Term::magic_reference(
            source
                .mint_magic_ref(crate::magic_ref_counter_words(43))
                .unwrap(),
            MagicPayload::with_save_hook(
                Arc::new(SaveTrackingMagic {
                    saves: AtomicUsize::new(0),
                }),
                reject_magic_save,
            ),
        );

        assert_eq!(
            transfer_term_to_vm(term, &VmIdentityDomain::new()),
            Err(TermTransferError::MagicReferenceSave(
                MagicReferenceSaveError::IdentityMismatch
            ))
        );
    }

    #[test]
    fn hostile_stripped_payload_drop_is_contained_and_forgets_the_panic_payload() {
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let reference = Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("peer@hostile-magic.test"),
                2,
                &[11, 1 << 17, 0],
            )
            .unwrap(),
        );
        let term = Term::magic_reference(
            reference,
            MagicPayload::new(Arc::new(HostileMagic {
                drops: Arc::clone(&drops),
                panic_payload_drops: Arc::clone(&panic_payload_drops),
            })),
        );

        let moved = transfer_term_to_vm(term, &VmIdentityDomain::new()).unwrap();
        assert!(moved.magic_payload().is_none());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stripping_one_source_alias_keeps_an_independent_magic_owner_exact() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@alias.test", 1);
        let payload = Arc::new(47_u64);
        let term = Term::magic_reference(
            source
                .mint_magic_ref(crate::magic_ref_counter_words(47))
                .unwrap(),
            MagicPayload::new(Arc::clone(&payload)),
        );
        let alias = term.clone();

        let moved = transfer_term_to_vm(term, &VmIdentityDomain::new()).unwrap();
        assert!(moved.magic_payload().is_none());
        let alias_payload = alias
            .magic_payload()
            .and_then(|payload| payload.downcast_arc::<u64>())
            .expect("source alias retains its payload");
        assert!(Arc::ptr_eq(&alias_payload, &payload));
        assert_eq!(Arc::strong_count(&payload), 3);
    }

    #[test]
    fn magic_preparation_reserve_is_exact_and_bypasses_zero_or_unchanged_census() {
        let local = VmIdentityDomain::new();
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let local_term = tracked_magic(&local, 51, Arc::clone(&payload), track_magic_save);
        let local_input = OffHeapTerm::detach(&local_term);
        let local_raw = local_input.as_term().raw_word();

        arm_magic_preparation_reserve_failure();
        let unchanged = transfer_off_heap_term_to_vm(local_input, &local)
            .unwrap()
            .into_term();
        assert_eq!(unchanged.raw_word(), local_raw);

        let source = VmIdentityDomain::new();
        activate(&source, "pid@zero-magic-reserve.test", 1);
        let pid = Term::pid(source.mint_pid(1, 0).unwrap());
        let moved = transfer_term_to_vm(pid, &VmIdentityDomain::new()).unwrap();
        assert_external(&moved, &source);

        let changed_magic = Term::magic_reference(
            external_ref("peer@reserve.test", 1, 52),
            MagicPayload::with_save_hook(Arc::clone(&payload), track_magic_save),
        );
        assert_eq!(
            transfer_term_to_vm(changed_magic, &VmIdentityDomain::new()),
            Err(TermTransferError::MagicReferencePreparationStorage)
        );
        assert_eq!(payload.saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn early_magic_transfer_errors_contain_every_hostile_payload() {
        for rejection in ["terminal", "nonportable", "reserve"] {
            let drops = Arc::new(AtomicUsize::new(0));
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let graph = Term::tuple(vec![
                hostile_magic(
                    external_ref("peer@hostile-early.test", 1, 61),
                    &drops,
                    &panic_payload_drops,
                ),
                hostile_magic(
                    external_ref("peer@hostile-early.test", 1, 62),
                    &drops,
                    &panic_payload_drops,
                ),
            ]);
            let result = match rejection {
                "terminal" => {
                    let destination = VmIdentityDomain::new();
                    let owner = VmIdentityRuntimeOwner::new(destination.clone());
                    drop(owner);
                    transfer_term_to_vm(graph, &destination)
                }
                "nonportable" => {
                    let nonportable = VmIdentityDomain::new();
                    let pid = Term::pid(nonportable.mint_pid(1, 0).unwrap());
                    transfer_term_to_vm(Term::tuple(vec![graph, pid]), &VmIdentityDomain::new())
                }
                "reserve" => {
                    arm_magic_preparation_reserve_failure();
                    transfer_term_to_vm(graph, &VmIdentityDomain::new())
                }
                _ => unreachable!(),
            };
            assert_eq!(
                result,
                Err(match rejection {
                    "terminal" => TermTransferError::DestinationTerminal,
                    "nonportable" => TermTransferError::NonPortableSource,
                    "reserve" => TermTransferError::MagicReferencePreparationStorage,
                    _ => unreachable!(),
                })
            );
            assert_eq!(drops.load(Ordering::Relaxed), 2, "{rejection}");
            assert_eq!(
                panic_payload_drops.load(Ordering::Relaxed),
                0,
                "{rejection}"
            );
        }
    }

    #[test]
    fn deferred_magic_saves_publish_monotonic_weak_entries_in_order() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@partial-save.test", 1);
        let registry = Arc::new(WeakSaveRegistry {
            saved: Mutex::new(Vec::new()),
        });
        let first_saves = Arc::new(AtomicUsize::new(0));
        let second_saves = Arc::new(AtomicUsize::new(0));
        let first = Term::magic_reference(
            source
                .mint_magic_ref(crate::magic_ref_counter_words(71))
                .unwrap(),
            MagicPayload::with_save_hook(
                Arc::new(WeakSaveMagic {
                    registry: Arc::clone(&registry),
                    allocation: Arc::new(()),
                    saves: Arc::clone(&first_saves),
                    rejection: None,
                }),
                weak_magic_save,
            ),
        );
        let source_alias = first.clone();
        let second = Term::magic_reference(
            source
                .mint_magic_ref(crate::magic_ref_counter_words(72))
                .unwrap(),
            MagicPayload::with_save_hook(
                Arc::new(WeakSaveMagic {
                    registry: Arc::clone(&registry),
                    allocation: Arc::new(()),
                    saves: Arc::clone(&second_saves),
                    rejection: Some(MagicReferenceSaveError::IdentityCollision),
                }),
                weak_magic_save,
            ),
        );

        let error = transfer_term_to_vm(Term::tuple(vec![first, second]), &VmIdentityDomain::new())
            .unwrap_err();
        assert_eq!(
            error,
            TermTransferError::MagicReferenceSave(MagicReferenceSaveError::IdentityCollision)
        );
        assert!(matches!(
            std::error::Error::source(&error)
                .and_then(|error| { error.downcast_ref::<MagicReferenceSaveError>() }),
            Some(MagicReferenceSaveError::IdentityCollision)
        ));
        assert_eq!(first_saves.load(Ordering::Relaxed), 1);
        assert_eq!(second_saves.load(Ordering::Relaxed), 1);
        let saved = registry.saved.lock().unwrap()[0].clone();
        assert!(saved.upgrade().is_some());
        drop(source_alias);
        assert!(saved.upgrade().is_none());
    }

    #[test]
    fn repeated_magic_alias_saves_once_per_occurrence_after_complete_rebuild() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@alias-save.test", 1);
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let magic = tracked_magic(&source, 76, Arc::clone(&payload), track_magic_save);
        let moved = transfer_term_to_vm(
            Term::tuple(vec![magic.clone(), magic]),
            &VmIdentityDomain::new(),
        )
        .unwrap();
        let ReprView::Tuple(elements) = moved.view() else {
            panic!("tuple")
        };
        assert_eq!(elements[0], elements[1]);
        assert!(elements.iter().all(|term| term.magic_payload().is_none()));
        assert_eq!(payload.saves.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn later_duplicate_map_validation_failure_publishes_no_magic_save() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@duplicate-map.test", 1);
        let payload = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let resource_drops = Arc::new(AtomicUsize::new(0));
        let native_drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let pair_resource: Arc<dyn ErasedResource> = Arc::new(PanickingResource {
            drops: Arc::clone(&resource_drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let pending_resource: Arc<dyn ErasedResource> = Arc::new(PanickingResource {
            drops: Arc::clone(&resource_drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let map = Term::map_from_pairs(vec![
            (
                Term::int(1),
                tracked_magic(&source, 77, Arc::clone(&payload), track_magic_save),
            ),
            (
                Term::int(2),
                Term::tuple(vec![
                    Term::resource(ResourceRef::from_erased(
                        pair_resource,
                        "test::PanickingResource",
                    )),
                    panicking_native_binary(&native_drops, &panic_payload_drops),
                ]),
            ),
        ]);
        let graph = Term::tuple(vec![
            panicking_native_binary(&native_drops, &panic_payload_drops),
            map,
            Term::resource(ResourceRef::from_erased(
                pending_resource,
                "test::PanickingResource",
            )),
        ]);

        arm_transferred_map_validation_failure();
        assert_eq!(
            transfer_term_to_vm(graph, &VmIdentityDomain::new()),
            Err(TermTransferError::DuplicateMapKey)
        );
        assert_eq!(payload.saves.load(Ordering::Relaxed), 0);
        assert_eq!(resource_drops.load(Ordering::Relaxed), 2);
        assert_eq!(native_drops.load(Ordering::Relaxed), 2);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn save_failure_contains_a_final_candidate_resource_drop() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@candidate-drop.test", 1);
        let magic = tracked_magic(
            &source,
            73,
            Arc::new(SaveTrackingMagic {
                saves: AtomicUsize::new(0),
            }),
            reject_magic_save,
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let resource: Arc<dyn ErasedResource> = Arc::new(PanickingResource {
            drops: Arc::clone(&drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let graph = Term::tuple(vec![
            magic,
            Term::resource(ResourceRef::from_erased(
                resource,
                "test::PanickingResource",
            )),
        ]);

        assert_eq!(
            transfer_term_to_vm(graph, &VmIdentityDomain::new()),
            Err(TermTransferError::MagicReferenceSave(
                MagicReferenceSaveError::IdentityMismatch
            ))
        );
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn save_failure_contains_a_final_native_binary_drop() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@candidate-native.test", 1);
        let magic = tracked_magic(
            &source,
            75,
            Arc::new(SaveTrackingMagic {
                saves: AtomicUsize::new(0),
            }),
            reject_magic_save,
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let graph = Term::tuple(vec![
            magic,
            panicking_native_binary(&drops, &panic_payload_drops),
        ]);

        assert_eq!(
            transfer_term_to_vm(graph, &VmIdentityDomain::new()),
            Err(TermTransferError::MagicReferenceSave(
                MagicReferenceSaveError::IdentityMismatch
            ))
        );
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn late_fun_creator_failure_contains_the_complete_environment() {
        let source = VmIdentityDomain::new();
        let creator = source.mint_pid(1, 0).unwrap();
        let resource_drops = Arc::new(AtomicUsize::new(0));
        let native_drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let resource: Arc<dyn ErasedResource> = Arc::new(PanickingResource {
            drops: Arc::clone(&resource_drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let fun = Term::fun(FunClosure {
            module: atom("magic_fun_failure"),
            function: atom("f"),
            arity: 0,
            fun_label: 0,
            env: vec![
                Term::resource(ResourceRef::from_erased(
                    resource,
                    "test::PanickingResource",
                )),
                panicking_native_binary(&native_drops, &panic_payload_drops),
            ],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: Some(creator),
        });

        arm_new_fun_creator_failure();
        assert_eq!(
            transfer_term_to_vm(fun, &VmIdentityDomain::new()),
            Err(TermTransferError::DestinationTerminal)
        );
        assert_eq!(resource_drops.load(Ordering::Relaxed), 1);
        assert_eq!(native_drops.load(Ordering::Relaxed), 1);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn magic_census_alignment_covers_every_compound_iterator_order() {
        let destination = VmIdentityDomain::new();
        let shared = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let equal_ref = external_ref("peer@equal-magic-locus.test", 1, 80);
        let equal_ref_pair = Term::tuple(vec![
            Term::magic_reference(
                equal_ref.clone(),
                MagicPayload::with_save_hook(Arc::clone(&shared), track_magic_save),
            ),
            Term::magic_reference(
                equal_ref,
                MagicPayload::with_save_hook(Arc::clone(&shared), collide_magic_save),
            ),
        ]);
        let flat = Term::map_from_pairs(vec![
            (
                Term::int(1),
                Term::magic_reference(
                    external_ref("peer@flat-magic-locus.test", 1, 81),
                    MagicPayload::with_save_hook(Arc::clone(&shared), track_magic_save),
                ),
            ),
            (
                Term::int(2),
                Term::magic_reference(
                    external_ref("peer@flat-magic-locus.test", 1, 82),
                    MagicPayload::with_save_hook(Arc::clone(&shared), collide_magic_save),
                ),
            ),
        ]);
        let hamt_key = Term::magic_reference(
            external_ref("peer@hamt-magic-locus.test", 1, 83),
            MagicPayload::with_save_hook(Arc::clone(&shared), track_magic_save),
        );
        let hamt_value = Term::magic_reference(
            external_ref("peer@hamt-magic-locus.test", 1, 84),
            MagicPayload::with_save_hook(Arc::clone(&shared), collide_magic_save),
        );
        let mut hamt_pairs: Vec<_> = (0..32)
            .map(|index| (Term::int(index), Term::int(index)))
            .collect();
        hamt_pairs.push((hamt_key, hamt_value));
        let hamt = Term::hamt_map(hamt_pairs.into_iter().collect());
        let fun = Term::fun(FunClosure {
            module: atom("magic_order"),
            function: atom("fun_order"),
            arity: 0,
            fun_label: 0,
            env: vec![
                Term::magic_reference(
                    external_ref("peer@fun-magic-locus.test", 1, 85),
                    MagicPayload::with_save_hook(Arc::clone(&shared), track_magic_save),
                ),
                Term::magic_reference(
                    external_ref("peer@fun-magic-locus.test", 1, 86),
                    MagicPayload::with_save_hook(Arc::clone(&shared), collide_magic_save),
                ),
            ],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let record = Term::native_record(NativeRecord {
            module: atom("magic_order"),
            name: atom("record_order"),
            is_exported: false,
            fields: vec![
                (
                    atom("first"),
                    Term::magic_reference(
                        external_ref("peer@record-magic-locus.test", 1, 87),
                        MagicPayload::with_save_hook(Arc::clone(&shared), track_magic_save),
                    ),
                ),
                (
                    atom("second"),
                    Term::magic_reference(
                        external_ref("peer@record-magic-locus.test", 1, 88),
                        MagicPayload::with_save_hook(Arc::clone(&shared), collide_magic_save),
                    ),
                ),
            ],
        });

        let moved = transfer_term_to_vm(
            Term::tuple(vec![equal_ref_pair, flat, hamt, fun, record]),
            &destination,
        )
        .unwrap();
        let ReprView::Tuple(roots) = moved.view() else {
            panic!("tuple")
        };
        let mut work = roots.iter().collect::<Vec<_>>();
        let mut ordinary_refs = 0;
        while let Some(term) = work.pop() {
            match term.view() {
                ReprView::Ref(_) => {
                    assert!(term.magic_payload().is_none());
                    ordinary_refs += 1;
                }
                ReprView::Tuple(elements) => work.extend(elements),
                ReprView::Map(map) => {
                    for (key, value) in map.iter() {
                        work.push(key);
                        work.push(value);
                    }
                }
                ReprView::HamtMap(map) => {
                    for (key, value) in map.iter() {
                        work.push(key);
                        work.push(value);
                    }
                }
                ReprView::Fun(closure) => work.extend(&closure.env),
                ReprView::NativeRecord(record) => {
                    work.extend(record.fields.iter().map(|(_, value)| value));
                }
                _ => {}
            }
        }
        assert_eq!(ordinary_refs, 10);
        assert_eq!(shared.saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn shared_payload_keeps_local_magic_and_strips_foreign_sibling() {
        let destination = VmIdentityDomain::new();
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "magic@shared-disposition.test", 1);
        let shared = Arc::new(SaveTrackingMagic {
            saves: AtomicUsize::new(0),
        });
        let local = tracked_magic(&destination, 89, Arc::clone(&shared), track_magic_save);
        let foreign = tracked_magic(&source, 90, Arc::clone(&shared), track_magic_save);

        let moved = transfer_term_to_vm(Term::tuple(vec![local, foreign]), &destination).unwrap();
        let ReprView::Tuple(elements) = moved.view() else {
            panic!("tuple")
        };
        let local_payload = elements[0]
            .magic_payload()
            .and_then(|payload| payload.downcast_arc::<SaveTrackingMagic>())
            .expect("destination-local payload survives");
        assert!(Arc::ptr_eq(&local_payload, &shared));
        assert!(elements[1].magic_payload().is_none());
        assert_external(&elements[1], &source);
        assert_eq!(shared.saves.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn external_only_compound_preserves_the_original_root() {
        let node = erly_symbols::Atom::known("peer@transfer.test");
        let pid = Pid::external(erly_symbols::Pid::new(node, 1, 0, 3));
        let term = Term::tuple(vec![Term::binary(vec![9; 4096]), Term::pid(pid)]);
        let input = OffHeapTerm::detach(&term);
        let original_word = input.as_term().raw_word();
        let moved = transfer_off_heap_term_to_vm(input, &VmIdentityDomain::new())
            .unwrap()
            .into_term();
        assert_eq!(moved.raw_word(), original_word);
    }

    #[test]
    fn transfer_externalizes_values_and_rebinds_the_fun_init_anchor() {
        let source = VmIdentityDomain::new();
        let _source_owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "source@transfer.test", 77);
        let destination = VmIdentityDomain::new();

        let pid = source.mint_pid(7, 2).unwrap();
        let port = source.mint_port(11).unwrap();
        let reference = source.mint_ref([9, 0, 0]).unwrap();
        let magic_ref = source
            .mint_magic_ref(crate::magic_ref_counter_words(91))
            .unwrap();
        let fun = FunClosure {
            module: atom("transfer"),
            function: atom("f"),
            arity: 0,
            fun_label: 0,
            env: vec![Term::reference(reference.clone())],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: Some(pid.clone()),
        };
        let improper = Term::cons(Term::port(port.clone()), Term::pid(pid.clone()));
        let flat = Term::map_from_pairs(vec![(
            Term::reference(reference.clone()),
            Term::port(port.clone()),
        )]);
        let hamt = Term::hamt_map(
            (0..33)
                .map(|index| {
                    if index == 0 {
                        (Term::pid(pid.clone()), Term::reference(reference.clone()))
                    } else {
                        (Term::int(index), Term::int(index))
                    }
                })
                .collect(),
        );
        let record = Term::native_record(NativeRecord {
            module: atom("transfer"),
            name: atom("record"),
            is_exported: false,
            fields: vec![
                (atom("pid"), Term::pid(pid.clone())),
                (atom("port"), Term::port(port)),
            ],
        });
        let term = Term::tuple(vec![
            improper,
            flat,
            hamt,
            Term::fun(fun),
            record,
            Term::magic_reference(magic_ref, MagicPayload::new(Arc::new(7_u64))),
        ]);

        let moved = transfer(&term, &destination).unwrap();
        let ReprView::Tuple(fields) = moved.view() else {
            panic!("tuple");
        };
        let ReprView::Cons(head, tail) = fields[0].view() else {
            panic!("cons");
        };
        assert_external(head, &source);
        assert_external(tail, &source);
        let ReprView::Map(map) = fields[1].view() else {
            panic!("flat map");
        };
        assert_external(&map[0].0, &source);
        assert_external(&map[0].1, &source);
        let ReprView::HamtMap(map) = fields[2].view() else {
            panic!("HAMT map");
        };
        let (key, value) = map
            .iter()
            .find(|(key, _)| matches!(key.view(), ReprView::Pid(_)))
            .expect("identity key");
        assert_external(key, &source);
        assert_external(value, &source);
        let ReprView::Fun(fun) = fields[3].view() else {
            panic!("fun");
        };
        assert_eq!(
            fun.creator
                .as_ref()
                .and_then(|creator| creator.local_parts(&destination)),
            Some((0, 0))
        );
        assert_external(&fun.env[0], &source);
        let ReprView::NativeRecord(record) = fields[4].view() else {
            panic!("native record");
        };
        assert_external(&record.fields[0].1, &source);
        assert_external(&record.fields[1].1, &source);
        assert!(
            fields[5].magic_payload().is_none(),
            "a foreign VM receives only the magic reference identity"
        );
        assert_external(&fields[5], &source);
    }

    #[test]
    fn terminal_source_can_transfer_its_retained_distribution_incarnation() {
        let source = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(source.clone());
        activate(&source, "source@terminal.test", 2);
        let term = Term::pid(source.mint_pid(1, 0).unwrap());
        drop(owner);
        assert!(!source.accepts_local_identity());

        let moved = transfer(&term, &VmIdentityDomain::new()).unwrap();
        assert_external(&moved, &source);
        let ReprView::Pid(pid) = moved.view() else {
            panic!("pid");
        };
        assert_eq!(pid.to_erly().node().as_str(), "source@terminal.test");
        assert_eq!(pid.to_erly().creation(), 2);
    }

    #[test]
    fn terminal_destination_rejects_before_transfer() {
        let destination = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(destination.clone());
        drop(owner);
        let external = Term::pid(Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("peer@terminal.test"),
            1,
            0,
            0,
        )));
        assert_eq!(
            transfer(&external, &destination),
            Err(TermTransferError::DestinationTerminal)
        );
    }

    #[test]
    fn transfer_context_reuses_one_snapshot_per_source_domain() {
        let source = VmIdentityDomain::new();
        let first_token = source.begin_distribution_incarnation().unwrap();
        let mut first_reservation =
            NodeIdentityReservation::exact(NodeName::parse("source@snapshot.test").unwrap(), 2)
                .unwrap();
        source
            .activate_distribution(&first_token, &mut first_reservation)
            .unwrap();

        let destination = VmIdentityDomain::new();
        let mut context = TransferContext {
            destination: &destination,
            source_leases: HashMap::new(),
            magic: Vec::new(),
            next_magic: 0,
        };
        let first = context.source_lease(&source).unwrap();

        source.finish_distribution_stop(first_token).unwrap();
        let second_token = source.begin_distribution_incarnation().unwrap();
        let mut second_reservation =
            NodeIdentityReservation::exact(NodeName::parse("source@snapshot.test").unwrap(), 3)
                .unwrap();
        source
            .activate_distribution(&second_token, &mut second_reservation)
            .unwrap();
        let second = context.source_lease(&source).unwrap();

        assert!(first.same_lease(&second));
        assert_eq!(second.creation(), 2);
        assert_eq!(context.source_leases.len(), 1);
    }

    #[test]
    fn transfer_is_stack_safe_for_deep_compounds() {
        const DEPTH: usize = 50_000;
        let domain = VmIdentityDomain::new();
        let mut term = Term::pid(domain.mint_pid(1, 0).unwrap());
        for _ in 0..DEPTH {
            term = Term::tuple(vec![term]);
        }
        let input = OffHeapTerm::detach(&term);
        let original_word = input.as_term().raw_word();
        let moved = transfer_off_heap_term_to_vm(input, &domain)
            .unwrap()
            .into_term();
        assert_eq!(moved.raw_word(), original_word);
        drop(moved);
    }

    #[test]
    fn changed_transfer_is_stack_safe_for_deep_compounds() {
        const DEPTH: usize = 50_000;
        let source = VmIdentityDomain::new();
        activate(&source, "source@deep-transfer.test", 4);
        let destination = VmIdentityDomain::new();
        let mut term = Term::pid(source.mint_pid(1, 0).unwrap());
        for _ in 0..DEPTH {
            term = Term::tuple(vec![term]);
        }
        let moved = transfer(&term, &destination).unwrap();
        let mut cursor = &moved;
        for _ in 0..DEPTH {
            let ReprView::Tuple(elements) = cursor.view() else {
                panic!("tuple");
            };
            cursor = &elements[0];
        }
        assert_external(cursor, &source);
        drop(moved);
    }

    #[test]
    fn changed_transfer_handles_a_shared_64_kib_subtree_per_occurrence() {
        const SHARED_BYTES: usize = 64 * 1024;
        const DAG_LEVELS: usize = 10;
        const LEAF_OCCURRENCES: usize = 1 << DAG_LEVELS;

        let source = VmIdentityDomain::new();
        activate(&source, "source@shared-transfer.test", 4);
        let destination = VmIdentityDomain::new();
        let leaf = Term::tuple(vec![
            Term::binary(vec![0xa5; SHARED_BYTES]),
            Term::pid(source.mint_pid(1, 0).unwrap()),
        ]);
        let mut root = leaf;
        for _ in 0..DAG_LEVELS {
            root = Term::tuple(vec![root.clone(), root]);
        }

        let moved = transfer(&root, &destination).unwrap();
        let mut work = vec![&moved];
        let mut binaries = 0;
        let mut pids = 0;
        while let Some(term) = work.pop() {
            match term.view() {
                ReprView::Tuple(elements) => work.extend(elements),
                ReprView::Binary(bytes) => {
                    assert_eq!(bytes.len(), SHARED_BYTES);
                    binaries += 1;
                }
                ReprView::Pid(_) => {
                    assert_external(term, &source);
                    pids += 1;
                }
                other => panic!("unexpected shared-DAG member: {other:?}"),
            }
        }
        assert_eq!(binaries, LEAF_OCCURRENCES);
        assert_eq!(pids, LEAF_OCCURRENCES);
    }

    #[test]
    fn transfer_recanonicalizes_lifecycle_stale_flat_map_order() {
        let source = VmIdentityDomain::new();
        let internal = Term::pid(source.mint_pid(1, 0).unwrap());
        let retained_external = Term::pid(Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("mnode@order.test"),
            1,
            0,
            1,
        )));
        let map = Term::map_from_pairs(vec![
            (internal, Term::int(1)),
            (retained_external, Term::int(2)),
        ]);
        let ReprView::Map(before) = map.view() else {
            panic!("flat map");
        };
        assert_eq!(
            before[0].0.as_pid().unwrap().to_erly().node().as_str(),
            "mnode@order.test"
        );
        let detached = OffHeapTerm::detach(&map);

        activate(&source, "anode@order.test", 4);
        let moved = transfer_off_heap_term_to_vm(detached, &VmIdentityDomain::new()).unwrap();
        let ReprView::Map(after) = moved.view() else {
            panic!("flat map");
        };
        assert_eq!(
            after[0].0.as_pid().unwrap().to_erly().node().as_str(),
            "anode@order.test",
            "destination admission must restore canonical map-key order"
        );
        assert_eq!(
            after[1].0.as_pid().unwrap().to_erly().node().as_str(),
            "mnode@order.test"
        );
    }

    #[test]
    fn flat_map_rebuild_rejects_duplicate_destination_keys() {
        assert_eq!(
            transferred_map(vec![
                (Term::int(1), Term::atom(erly_symbols::Atom::known("first"))),
                (
                    Term::int(1),
                    Term::atom(erly_symbols::Atom::known("second"))
                ),
            ]),
            Err(TermTransferError::DuplicateMapKey)
        );
    }

    #[test]
    fn hamt_sized_map_rebuild_rejects_duplicate_destination_keys() {
        let mut pairs: Vec<_> = (0..33)
            .map(|index| (Term::int(index), Term::int(index)))
            .collect();
        pairs.push((
            Term::int(17),
            Term::atom(erly_symbols::Atom::known("duplicate")),
        ));
        assert_eq!(
            transferred_map(pairs),
            Err(TermTransferError::DuplicateMapKey)
        );
    }
}
