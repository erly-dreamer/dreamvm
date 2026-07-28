//! Destination-aware, stack-safe movement between VM identity domains.

use std::collections::HashMap;
use std::fmt;

use crate::{
    AtomIndex, ExternalNodeLease, FunClosure, MagicPayload, NativeRecord, OffHeapScope,
    OffHeapTerm, Pid, Port, Ref, ReprOwned, ReprView, Term, VmIdentityDomain,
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
}

impl fmt::Display for TermTransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationTerminal => f.write_str("the destination VM is terminal"),
            Self::NonPortableSource => {
                f.write_str("a non-distributed VM identity cannot cross VM boundaries")
            }
            Self::DuplicateMapKey => f.write_str("two map keys become equal in the destination VM"),
        }
    }
}

impl std::error::Error for TermTransferError {}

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
    FinishMagic(MagicPayload),
}

struct TransferContext<'a> {
    destination: &'a VmIdentityDomain,
    source_leases: HashMap<usize, ExternalNodeLease>,
}

fn transferred_map(mut pairs: Vec<(Term, Term)>) -> Result<Term, TermTransferError> {
    // Crossing a VM is a destination admission boundary equivalent to decoding
    // `MAP_EXT`, not an in-place mutation of the source map. Re-establish
    // canonical key order for both flat and HAMT inputs. Distinct
    // provenance-bearing keys can become equal after foreign Internal
    // identities are externalized; OTP's ETF decoder rejects duplicate map
    // keys, so do not let a HAMT insertion silently choose one value.
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
    if pairs
        .windows(2)
        .any(|adjacent| adjacent[0].0 == adjacent[1].0)
    {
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

    fn preflight(&mut self, root: &Term) -> Result<bool, TermTransferError> {
        let mut changed = false;
        let mut work = vec![root];
        while let Some(term) = work.pop() {
            match term.view() {
                ReprView::Pid(pid) => {
                    changed |= self.needs_transfer(pid.internal_domain())?;
                }
                ReprView::Port(port) => {
                    changed |= self.needs_transfer(port.internal_domain())?;
                }
                ReprView::Ref(reference) => {
                    changed |= self.needs_transfer(reference.internal_domain())?;
                }
                ReprView::Tuple(elements) => work.extend(elements),
                ReprView::Cons(head, tail) => {
                    work.push(tail);
                    work.push(head);
                }
                ReprView::Map(map) => {
                    for (key, value) in map.iter() {
                        work.push(value);
                        work.push(key);
                    }
                }
                ReprView::HamtMap(map) => {
                    for (key, value) in map.iter() {
                        work.push(value);
                        work.push(key);
                    }
                }
                ReprView::Fun(closure) => {
                    if let Some(creator) = closure.creator.as_ref() {
                        changed |= creator.local_parts(self.destination) != Some((0, 0));
                    }
                    work.extend(&closure.env);
                }
                ReprView::NativeRecord(record) => {
                    work.extend(record.fields.iter().map(|(_, value)| value));
                }
                _ => {}
            }
        }
        Ok(changed)
    }
}

/// Prepare a term for admission to `destination`.
///
/// Same-VM Internal identities and all External identities retain their
/// provenance. Every foreign Internal identity is projected once per source
/// domain through one atomic wire+lease snapshot and rebuilt as External. A
/// local fun is the exception: OTP discards its wire creator, so destination
/// admission replaces that field with the destination VM's init-pid anchor.
/// The explicit worklist covers every compound position without Rust recursion.
///
/// A borrowed preflight avoids rebuilding an unchanged value and returns the
/// owned input root verbatim. When conversion is needed, one consuming
/// iterative pass rebuilds the value in time linear in visited term
/// occurrences. Shared compound subtrees are visited once per occurrence, not
/// once per distinct allocation.
fn transfer_term_to_vm(
    term: Term,
    destination: &VmIdentityDomain,
) -> Result<Term, TermTransferError> {
    if !destination.accepts_local_identity() {
        return Err(TermTransferError::DestinationTerminal);
    }

    let mut context = TransferContext {
        destination,
        source_leases: HashMap::new(),
    };
    if !context.preflight(&term)? {
        return Ok(term);
    }

    let mut work = vec![Work::Visit(term)];
    let mut values = Vec::new();

    while let Some(step) = work.pop() {
        match step {
            Work::Visit(term) => {
                let magic = term.magic_payload().cloned();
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
                    values.push(term);
                    continue;
                }
                match term.into_repr_owned() {
                    ReprOwned::Pid(pid) => values.push(Term::pid(context.pid(pid)?)),
                    ReprOwned::Port(port) => values.push(Term::port(context.port(port)?)),
                    ReprOwned::Ref(reference) => {
                        let reference = context.reference(reference)?;
                        if let Some(payload) = magic {
                            work.push(Work::FinishMagic(payload));
                        }
                        values.push(Term::reference(reference));
                    }
                    ReprOwned::Tuple(elements) => {
                        let len = elements.len();
                        work.push(Work::FinishTuple(len));
                        work.extend(elements.into_iter().rev().map(Work::Visit));
                    }
                    ReprOwned::Cons(head, tail) => {
                        work.push(Work::FinishCons);
                        work.push(Work::Visit(tail));
                        work.push(Work::Visit(head));
                    }
                    ReprOwned::Map(map) => {
                        let pairs = map.into_vec();
                        let len = pairs.len();
                        work.push(Work::FinishMap(len));
                        for (key, value) in pairs.into_iter().rev() {
                            work.push(Work::Visit(value));
                            work.push(Work::Visit(key));
                        }
                    }
                    ReprOwned::HamtMap(map) => {
                        let pairs: Vec<_> = map.into_iter().collect();
                        let len = pairs.len();
                        work.push(Work::FinishMap(len));
                        for (key, value) in pairs.into_iter().rev() {
                            work.push(Work::Visit(value));
                            work.push(Work::Visit(key));
                        }
                    }
                    ReprOwned::Fun(mut closure) => {
                        let env = std::mem::take(&mut closure.env);
                        let env_len = env.len();
                        if closure.creator.is_some() {
                            closure.creator = Some(context.new_fun_creator()?);
                        }
                        work.push(Work::FinishFun { closure, env_len });
                        work.extend(env.into_iter().rev().map(Work::Visit));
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
                        work.push(Work::FinishRecord {
                            module,
                            name,
                            is_exported,
                            fields: field_names,
                        });
                        work.extend(field_values.into_iter().rev().map(Work::Visit));
                    }
                    leaf => values.push(Term::from_repr_owned(leaf)),
                }
            }
            Work::FinishTuple(len) => {
                let start = values.len() - len;
                let elements = values.drain(start..).collect();
                values.push(Term::tuple(elements));
            }
            Work::FinishCons => {
                let tail = values.pop().expect("cons tail");
                let head = values.pop().expect("cons head");
                values.push(Term::cons(head, tail));
            }
            Work::FinishMap(len) => {
                let start = values.len() - len * 2;
                let pairs: Vec<_> = {
                    let mut children = values.drain(start..);
                    (0..len)
                        .map(|_| {
                            (
                                children.next().expect("map key"),
                                children.next().expect("map value"),
                            )
                        })
                        .collect()
                };
                values.push(transferred_map(pairs)?);
            }
            Work::FinishFun {
                mut closure,
                env_len,
            } => {
                let start = values.len() - env_len;
                closure.env = values.drain(start..).collect();
                values.push(Term::fun(closure));
            }
            Work::FinishRecord {
                module,
                name,
                is_exported,
                fields,
            } => {
                let start = values.len() - fields.len();
                let field_values: Vec<_> = values.drain(start..).collect();
                values.push(Term::native_record(NativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: fields.into_iter().zip(field_values).collect(),
                }));
            }
            Work::FinishMagic(payload) => {
                let reference = values
                    .pop()
                    .expect("magic reference identity")
                    .as_reference()
                    .expect("magic finish follows a reference")
                    .clone();
                values.push(Term::magic_reference(reference, payload));
            }
        }
    }

    debug_assert_eq!(values.len(), 1);
    Ok(values.pop().expect("transfer produces one root"))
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
        AtomIndex, FunKind, MagicPayload, NativeRecord, NodeIdentityReservation, NodeName,
        VmIdentityRuntimeOwner,
    };
    use std::sync::Arc;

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
        assert!(fields[5].magic_payload().is_some());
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
