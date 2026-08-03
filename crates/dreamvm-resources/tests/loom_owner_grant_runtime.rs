//! Loom checks for the production owner-grant authority and recovery slot.
//!
//! The model uses only the public production wrapper. It proves that the
//! packed `Accepted -> InFlight` transition wins before a physical-owner token
//! exists, and that lifecycle close, completion, exceptional deposit, and
//! recovery-slot drain preserve one owner across their real authority handles.

#![cfg(loom)]

use dreamvm_resources::owner_grant_runtime::{
    AcceptedGrant, DestinationLifecycleAuthority, GrantRefusalReason, HomeGrantAuthority,
    OwnerGrantSet, RecoveryOwner, SourceRecovery, TerminalCleanup, TerminalClose, VmGrantAuthority,
};
use dreamvm_term::VmIdentityDomain;
use loom::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use loom::thread;

struct Owner {
    value: usize,
    drops: Arc<AtomicUsize>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn owner(value: usize) -> (Owner, Arc<AtomicUsize>) {
    let drops = Arc::new(AtomicUsize::new(0));
    (
        Owner {
            value,
            drops: Arc::clone(&drops),
        },
        drops,
    )
}

fn assert_returned_once(owner: Owner, value: usize, drops: &AtomicUsize) {
    assert_eq!(owner.value, value);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(owner);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

fn authorities<T>(
    scheduler_count: usize,
) -> (
    VmGrantAuthority<T>,
    Vec<HomeGrantAuthority<T>>,
    Vec<DestinationLifecycleAuthority<T>>,
) {
    let (vm, homes, lifecycle) = OwnerGrantSet::new(VmIdentityDomain::new(), scheduler_count)
        .expect("test topology is valid")
        .expect("multi-scheduler topology installs authority")
        .into_parts();
    (vm, homes.into_vec(), lifecycle.into_vec())
}

fn accepted<T>(
    source: &mut HomeGrantAuthority<T>,
    destination: &mut HomeGrantAuthority<T>,
) -> AcceptedGrant<T> {
    let demand = destination
        .publish_demand()
        .expect("destination publishes demand");
    let offered = source.offer(demand).expect("source offers demand");
    destination
        .accept(offered)
        .expect("destination accepts source")
}

fn source_recovery<T>(owner: RecoveryOwner<T>) -> SourceRecovery<T> {
    match owner {
        RecoveryOwner::Source(recovery) => recovery,
        RecoveryOwner::Terminal(_) => panic!("expected source recovery"),
    }
}

fn terminal_recovery<T>(owner: RecoveryOwner<T>) -> TerminalCleanup<T> {
    match owner {
        RecoveryOwner::Terminal(cleanup) => cleanup,
        RecoveryOwner::Source(_) => panic!("expected terminal cleanup"),
    }
}

#[test]
fn close_before_transfer_returns_the_unchanged_source_owner() {
    loom::model(|| {
        let (mut vm, mut homes, mut lifecycle) = authorities::<Owner>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = accepted(&mut source[0], &mut destination[0]);
        let (owner, drops) = owner(11);

        assert_eq!(
            vm.close_destination(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table"),
            TerminalClose::NoFlightOutstanding
        );
        let refusal = source[0]
            .begin_transfer(accepted, owner)
            .expect_err("closed acceptance cannot publish an owner");
        assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
        let (accepted, owner) = refusal.into_parts();
        drop(accepted);
        assert_eq!(vm.proof_recovery_lock_count(), 0);
        assert_returned_once(owner, 11, &drops);
    });
}

#[test]
fn transfer_before_close_recovers_one_terminal_owner() {
    loom::model(|| {
        let (mut vm, mut homes, mut lifecycle) = authorities::<Owner>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = accepted(&mut source[0], &mut destination[0]);
        let (owner, drops) = owner(13);
        let flight = source[0]
            .begin_transfer(accepted, owner)
            .expect("source publishes flight atomically");

        assert_eq!(vm.proof_recovery_lock_count(), 0);
        assert_eq!(
            vm.close_destination(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table"),
            TerminalClose::FlightRecoveryPending
        );
        drop(flight);
        let cleanup = terminal_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table")
                .expect("flight deposited owner"),
        );
        let owner = cleanup
            .finish(&mut vm)
            .expect("VM authority finishes exact terminal flight");
        assert_returned_once(owner, 13, &drops);
    });
}

#[test]
fn close_races_the_only_accepted_to_in_flight_operation() {
    loom::model(|| {
        let (vm, homes, lifecycle) = authorities::<Owner>(2);
        let mut homes = homes.into_iter();
        let mut source = homes.next().expect("source home exists");
        let mut destination = homes.next().expect("destination home exists");
        let mut lifecycle = lifecycle.into_iter();
        let _source_lifecycle = lifecycle.next().expect("source lifecycle exists");
        let destination_lifecycle = lifecycle.next().expect("destination lifecycle exists");
        let accepted = accepted(&mut source, &mut destination);
        let (owner, drops) = owner(17);

        let transfer = thread::spawn(move || {
            let result = source.begin_transfer(accepted, owner);
            (source, result)
        });
        let close = thread::spawn(move || {
            let mut vm = vm;
            let mut lifecycle = destination_lifecycle;
            let result = vm
                .close_destination(&mut lifecycle)
                .expect("lifecycle handle belongs to table");
            (vm, lifecycle, result)
        });
        let (_source, transfer) = transfer.join().expect("transfer completes");
        let (mut vm, mut lifecycle, close) = close.join().expect("close completes");

        match transfer {
            Ok(flight) => {
                assert_eq!(close, TerminalClose::FlightRecoveryPending);
                drop(flight);
                let cleanup = terminal_recovery(
                    vm.take_recovery(&mut lifecycle)
                        .expect("lifecycle handle belongs to table")
                        .expect("flight deposited owner"),
                );
                let owner = cleanup
                    .finish(&mut vm)
                    .expect("VM authority finishes exact terminal flight");
                assert_returned_once(owner, 17, &drops);
            }
            Err(refusal) => {
                assert_eq!(close, TerminalClose::NoFlightOutstanding);
                assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
                let (accepted, owner) = refusal.into_parts();
                drop(accepted);
                assert_eq!(vm.proof_recovery_lock_count(), 0);
                assert_returned_once(owner, 17, &drops);
            }
        }
    });
}

#[test]
fn destination_completion_races_close_without_losing_the_flight() {
    loom::model(|| {
        let (vm, homes, lifecycle) = authorities::<Owner>(2);
        let mut homes = homes.into_iter();
        let mut source = homes.next().expect("source home exists");
        let mut destination = homes.next().expect("destination home exists");
        let mut lifecycle = lifecycle.into_iter();
        let _source_lifecycle = lifecycle.next().expect("source lifecycle exists");
        let destination_lifecycle = lifecycle.next().expect("destination lifecycle exists");
        let accepted = accepted(&mut source, &mut destination);
        let (owner, drops) = owner(19);
        let flight = source
            .begin_transfer(accepted, owner)
            .expect("source publishes flight atomically");

        let complete = thread::spawn(move || {
            let result = destination.complete_flight(flight);
            (destination, result)
        });
        let close = thread::spawn(move || {
            let mut vm = vm;
            let mut lifecycle = destination_lifecycle;
            let result = vm
                .close_destination(&mut lifecycle)
                .expect("lifecycle handle belongs to table");
            (vm, lifecycle, result)
        });
        let (_destination, completed) = complete.join().expect("completion finishes");
        let (mut vm, mut lifecycle, close) = close.join().expect("close finishes");

        match completed {
            Ok(completed) => {
                assert_eq!(close, TerminalClose::NoFlightOutstanding);
                assert_returned_once(completed.into_owner(), 19, &drops);
            }
            Err(refusal) => {
                assert_eq!(close, TerminalClose::FlightRecoveryPending);
                assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
                drop(refusal.into_capability());
                let cleanup = terminal_recovery(
                    vm.take_recovery(&mut lifecycle)
                        .expect("lifecycle handle belongs to table")
                        .expect("refused flight deposited owner"),
                );
                let owner = cleanup
                    .finish(&mut vm)
                    .expect("VM authority finishes exact terminal flight");
                assert_returned_once(owner, 19, &drops);
            }
        }
    });
}

#[test]
fn drain_races_deposit_and_both_observations_recover_later() {
    loom::model(|| {
        let (vm, homes, lifecycle) = authorities::<Owner>(2);
        let mut homes = homes.into_iter();
        let mut source = homes.next().expect("source home exists");
        let mut destination = homes.next().expect("destination home exists");
        let mut lifecycle = lifecycle.into_iter();
        let _source_lifecycle = lifecycle.next().expect("source lifecycle exists");
        let destination_lifecycle = lifecycle.next().expect("destination lifecycle exists");
        let accepted = accepted(&mut source, &mut destination);
        let (owner, drops) = owner(23);
        let flight = source
            .begin_transfer(accepted, owner)
            .expect("source publishes flight atomically");

        let deposit = thread::spawn(move || drop(flight));
        let drain = thread::spawn(move || {
            let mut vm = vm;
            let mut lifecycle = destination_lifecycle;
            let observed = vm
                .take_recovery(&mut lifecycle)
                .expect("lifecycle handle belongs to table");
            (vm, lifecycle, observed)
        });
        deposit.join().expect("deposit completes");
        let (mut vm, mut lifecycle, observed) = drain.join().expect("drain completes");
        let recovery = match observed {
            Some(owner) => source_recovery(owner),
            None => source_recovery(
                vm.take_recovery(&mut lifecycle)
                    .expect("lifecycle handle belongs to table")
                    .expect("later exact drain sees deposited owner"),
            ),
        };
        let owner = source
            .restore(recovery)
            .expect("exact source restores owner")
            .into_owner();
        assert_returned_once(owner, 23, &drops);
    });
}

#[test]
fn source_classification_then_close_redeposits_for_terminal_drain() {
    loom::model(|| {
        let (mut vm, mut homes, mut lifecycle) = authorities::<Owner>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = accepted(&mut source[0], &mut destination[0]);
        let (owner, drops) = owner(29);
        let flight = source[0]
            .begin_transfer(accepted, owner)
            .expect("source publishes flight atomically");
        drop(flight);
        let recovery = source_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table")
                .expect("flight deposited owner"),
        );

        assert_eq!(
            vm.close_destination(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table"),
            TerminalClose::FlightRecoveryPending
        );
        let refusal = source[0]
            .restore(recovery)
            .expect_err("close wins before source restoration");
        assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
        drop(refusal.into_capability());
        let cleanup = terminal_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("lifecycle handle belongs to table")
                .expect("failed source restore re-deposited owner"),
        );
        let owner = cleanup
            .finish(&mut vm)
            .expect("VM authority finishes exact terminal flight");
        assert_returned_once(owner, 29, &drops);
    });
}

#[test]
fn taken_source_recovery_restore_races_close_with_one_owner() {
    loom::model(|| {
        let (mut vm, homes, lifecycle) = authorities::<Owner>(2);
        let mut homes = homes.into_iter();
        let mut source = homes.next().expect("source home exists");
        let mut destination = homes.next().expect("destination home exists");
        let mut lifecycle = lifecycle.into_iter();
        let _source_lifecycle = lifecycle.next().expect("source lifecycle exists");
        let mut destination_lifecycle = lifecycle.next().expect("destination lifecycle exists");
        let accepted = accepted(&mut source, &mut destination);
        let (owner, drops) = owner(31);
        let flight = source
            .begin_transfer(accepted, owner)
            .expect("source publishes flight atomically");
        drop(flight);
        let recovery = source_recovery(
            vm.take_recovery(&mut destination_lifecycle)
                .expect("lifecycle handle belongs to table")
                .expect("flight deposited owner"),
        );

        let restore = thread::spawn(move || {
            let result = source.restore(recovery);
            (source, result)
        });
        let close = thread::spawn(move || {
            let result = vm
                .close_destination(&mut destination_lifecycle)
                .expect("lifecycle handle belongs to table");
            (vm, destination_lifecycle, result)
        });
        let (_source, restored) = restore.join().expect("source restore completes");
        let (mut vm, mut lifecycle, closed) = close.join().expect("close completes");

        match restored {
            Ok(completed) => {
                assert_eq!(closed, TerminalClose::NoFlightOutstanding);
                assert_returned_once(completed.into_owner(), 31, &drops);
            }
            Err(refusal) => {
                assert_eq!(closed, TerminalClose::FlightRecoveryPending);
                assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
                drop(refusal.into_capability());
                let cleanup = terminal_recovery(
                    vm.take_recovery(&mut lifecycle)
                        .expect("lifecycle handle belongs to table")
                        .expect("failed restore re-deposited owner"),
                );
                let owner = cleanup
                    .finish(&mut vm)
                    .expect("VM authority finishes exact terminal flight");
                assert_returned_once(owner, 31, &drops);
            }
        }
    });
}
