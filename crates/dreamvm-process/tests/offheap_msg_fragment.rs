//! `message_queue_data => off_heap`: off-heap message-queue fragments.
//!
//! OTP lets a process opt its mailbox off the process heap
//! (`spawn_opt(_, [{message_queue_data, off_heap}])` /
//! `process_flag(message_queue_data, off_heap)`). Off-heap messages live in
//! their own heap fragments that the receiver's garbage collector does NOT
//! scan, so a high-mailbox process pays no GC-scan cost for its queued
//! messages (`erl_message.c`: off-heap fragments are not in `setup_rootset`).
//!
//! These tests pin the DREAM implementation of that behaviour:
//!
//! - **Storage.** A message delivered to an `off_heap` process is copied into a
//!   heap-independent off-heap fragment (`Arena::off_heap`, `Box`/`Arc`-RAII),
//!   NOT the receiver's young `Region`, so the young generation does not grow.
//!   An `on_heap` (default) message DOES land in the young region.
//! - **Rootset exclusion.** The off-heap message is absent from
//!   `Inbox::visit_roots_mut`, the GC traversal the scheduler feeds to
//!   `gc_minor`, so
//!   the copying collector never scans it. The `on_heap` message IS a root.
//! - **Memory safety across the collector.** An off-heap message SURVIVES a
//!   receiver minor GC value-preserved (it is owned by the inbox entry, not the
//!   collectable region), and is FREED on consume (RAII drop of the entry).
//!   This is the arc-A / detach hazard class: the fragment must outlive the
//!   receiver GC yet not leak. Run under `--features unsafe-arena` + ASan
//!   (`-Zsanitizer=address`) to prove no UAF and no leak.
//! - **Runtime flag switch is UAF-safe.** A message delivered while the process
//!   was in `on_heap` mode stays a young-region GC root even after the process
//!   later switches to `off_heap`, so the switch can never orphan an on-heap
//!   message into the bulk-reclaimed from-space. The marker is per-message, not
//!   per-process.
//!
//! Under the flip-OFF (`--no-default-features`) reference collector there is no
//! moving young region, so the residency/rootset assertions are meaningful only
//! with `unsafe-arena` on; the flag round-trip is checked in every build.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_process::{MsgToken, PidGenerator, Process, SpawnOpts};
use dreamvm_term::{Term, VmIdentityDomain};

fn make_process(domain: &VmIdentityDomain, pid_gen: &PidGenerator, opts: SpawnOpts) -> Process {
    let number = pid_gen.next();
    let pid = domain
        .mint_pid(number.id, number.serial)
        .expect("generated local pid is valid");
    Process::new(domain.clone(), pid, opts)
}

/// A three-element integer list `[a, b, c]` -- three cons cells, so it is a
/// genuine heap term whose storage residency is observable (an immediate int
/// would exercise no arena).
fn list3(a: i64, b: i64, c: i64) -> Term {
    Term::cons(
        Term::int(a),
        Term::cons(Term::int(b), Term::cons(Term::int(c), Term::nil())),
    )
}

fn inbox_root_count(process: &mut Process) -> usize {
    let mut count = 0usize;
    let _authority = process.inbox.visit_roots_mut(|_, _| count += 1);
    count
}

/// `spawn_opt(_, [{message_queue_data, off_heap}])` sets the flag; the default
/// (and `on_heap`) leaves it clear. The BIF/`process_flag` path writes the same
/// `flags.message_queue_data_off_heap` field, exercised by the runtime-switch
/// test below.
#[test]
fn spawn_opt_message_queue_data_sets_the_flag() {
    let domain = VmIdentityDomain::new();
    let pid_gen = PidGenerator::new();
    let default = make_process(&domain, &pid_gen, SpawnOpts::default());
    assert!(
        !default.flags.message_queue_data_off_heap,
        "default mailbox mode is on_heap"
    );

    let off = make_process(
        &domain,
        &pid_gen,
        SpawnOpts {
            message_queue_data_off_heap: Some(true),
            ..SpawnOpts::default()
        },
    );
    assert!(
        off.flags.message_queue_data_off_heap,
        "spawn_opt {{message_queue_data, off_heap}} sets the flag"
    );

    let on = make_process(
        &domain,
        &pid_gen,
        SpawnOpts {
            message_queue_data_off_heap: Some(false),
            ..SpawnOpts::default()
        },
    );
    assert!(
        !on.flags.message_queue_data_off_heap,
        "explicit on_heap leaves the flag clear"
    );
}

/// An `on_heap` (default) process's delivered message is a young-region GC root;
/// this holds in every build and is the positive control the `off_heap` tests
/// contrast against.
#[test]
fn on_heap_message_is_a_gc_root() {
    let domain = VmIdentityDomain::new();
    let pid_gen = PidGenerator::new();
    let mut p = make_process(&domain, &pid_gen, SpawnOpts::default());
    p.push_msg_token(list3(1, 2, 3), MsgToken::Undefined);
    assert_eq!(
        inbox_root_count(&mut p),
        1,
        "an on_heap message is a GC root"
    );
}

// -- The residency / rootset / collector-safety behaviour is only meaningful
//    with the copying collector live (the flip). Under the reference collector
//    there is no moving young region to keep the message out of. --------------

#[cfg(feature = "unsafe-arena")]
mod arena {
    use super::*;

    /// Drive a minor GC over exactly the scheduler's mailbox rootset (the
    /// on-heap messages; off-heap fragments are excluded by `roots_mut`). A
    /// collection no longer mutates thread-local arena context; the scheduler's
    /// context-in guard remains the sole owner of that dynamic scope.
    fn minor_gc(p: &mut Process) {
        let mut roots = dreamvm_gc::Rootset::with_capacity(4);
        let _authority = p.inbox.visit_roots_mut(|_, root| roots.push(root));
        p.heap.gc_minor_roots(&mut roots, None);
    }

    /// Storage + rootset: an `off_heap` message does NOT grow the receiver's
    /// young region and is EXCLUDED from the GC rootset; an `on_heap` message
    /// does grow it and IS a root. Same message, opposite residency.
    #[test]
    fn off_heap_message_bypasses_the_young_region_and_the_rootset() {
        let domain = VmIdentityDomain::new();
        let pid_gen = PidGenerator::new();

        // off_heap: the message lands in a fragment, not the young region.
        let mut off = make_process(
            &domain,
            &pid_gen,
            SpawnOpts {
                message_queue_data_off_heap: Some(true),
                ..SpawnOpts::default()
            },
        );
        let young_before = off.heap.young_len();
        off.push_msg_token(list3(1, 2, 3), MsgToken::Undefined);
        assert_eq!(
            off.heap.young_len(),
            young_before,
            "an off_heap message must NOT grow the receiver's young region"
        );
        assert_eq!(
            inbox_root_count(&mut off),
            0,
            "an off_heap message must be excluded from the GC rootset"
        );
        assert_eq!(
            off.inbox.peek_all(),
            vec![list3(1, 2, 3)],
            "the off_heap message is intact and readable"
        );

        // on_heap: the same message grows the young region and is a root.
        let mut on = make_process(&domain, &pid_gen, SpawnOpts::default());
        let young_before = on.heap.young_len();
        on.push_msg_token(list3(1, 2, 3), MsgToken::Undefined);
        assert!(
            on.heap.young_len() > young_before,
            "an on_heap message is copied into the young region ({} -> {})",
            young_before,
            on.heap.young_len()
        );
        assert_eq!(
            inbox_root_count(&mut on),
            1,
            "an on_heap message is a GC root"
        );
    }

    /// Memory safety: an off-heap message SURVIVES a receiver minor GC even
    /// though it is not a root, and its value is preserved -- the fragment is
    /// owned by the inbox entry, so the collector neither relocates nor frees
    /// it. The `on_heap` arm is the control: it IS a root and is relocated
    /// correctly. Under ASan this arm proves the off-heap fragment does not
    /// dangle across the collection (the arc-A hazard).
    #[test]
    fn messages_survive_a_receiver_minor_gc_in_both_modes() {
        let domain = VmIdentityDomain::new();
        let pid_gen = PidGenerator::new();
        for off_heap in [false, true] {
            let mut p = make_process(
                &domain,
                &pid_gen,
                SpawnOpts {
                    message_queue_data_off_heap: Some(off_heap),
                    ..SpawnOpts::default()
                },
            );
            p.push_msg_token(list3(7, 8, 9), MsgToken::Undefined);

            // The scheduler's rootset for this process's minor GC: exactly the
            // on-heap mailbox roots (plus registers/stack, empty here).
            minor_gc(&mut p);

            assert_eq!(
                p.inbox.peek_all(),
                vec![list3(7, 8, 9)],
                "message value must be preserved across a minor GC (off_heap={off_heap})"
            );
        }
    }

    /// Free-on-consume: consuming an off-heap message drops the inbox entry,
    /// and RAII frees the off-heap fragment. A subsequent GC + process drop must
    /// stay clean (no use-after-free of the freed fragment, no leak). ASan is
    /// the real oracle here; the logical assertions guard the plumbing.
    #[test]
    fn off_heap_message_is_freed_on_consume() {
        let domain = VmIdentityDomain::new();
        let pid_gen = PidGenerator::new();
        let mut p = make_process(
            &domain,
            &pid_gen,
            SpawnOpts {
                message_queue_data_off_heap: Some(true),
                ..SpawnOpts::default()
            },
        );
        p.push_msg_token(list3(1, 1, 1), MsgToken::Undefined);
        p.push_msg_token(list3(2, 2, 2), MsgToken::Undefined);
        assert_eq!(p.inbox.message_len(), 2);

        // Consume (remove + drop) the first message -> its off-heap fragment is
        // freed by RAII here, while the second is still queued.
        let removed = p
            .inbox
            .flush_first_matching_message(|t| *t == list3(1, 1, 1));
        assert!(removed, "the first off_heap message was consumed");
        assert_eq!(p.inbox.message_len(), 1);

        // GC after the free: the collector must not touch the freed fragment,
        // and the survivor stays intact.
        minor_gc(&mut p);
        assert_eq!(
            p.inbox.peek_all(),
            vec![list3(2, 2, 2)],
            "the surviving off_heap message is intact after the peer was freed"
        );
        // p drops here: the remaining fragment is freed. ASan validates.
    }

    /// UAF-safety across a runtime mode switch (the load-bearing invariant). A
    /// message delivered while `on_heap` is a young-region root; after the
    /// process switches to `off_heap`, a newly-delivered message is an off-heap
    /// fragment. The pre-switch message MUST stay a root (else a minor GC frees
    /// its young-region cells while the inbox still points at them = UAF). Both
    /// survive the GC value-preserved.
    #[test]
    fn runtime_switch_keeps_pre_switch_message_rooted() {
        let domain = VmIdentityDomain::new();
        let pid_gen = PidGenerator::new();
        let mut p = make_process(&domain, &pid_gen, SpawnOpts::default());

        // Delivered while on_heap: a young-region root.
        p.push_msg_token(list3(1, 2, 3), MsgToken::Undefined);
        // Switch to off_heap (the process_flag/2 runtime effect).
        p.flags.message_queue_data_off_heap = true;
        // Delivered while off_heap: an off-heap fragment.
        p.push_msg_token(list3(4, 5, 6), MsgToken::Undefined);

        assert_eq!(
            inbox_root_count(&mut p),
            1,
            "only the pre-switch on_heap message is a GC root; the post-switch \
             off_heap message is excluded"
        );

        // The GC relocates the rooted on-heap message and leaves the off-heap
        // fragment in place. Both must read back correct -- if the pre-switch
        // message had been wrongly excluded, its cells would be freed here and
        // this read would be a UAF (ASan) or a corrupt value.
        minor_gc(&mut p);

        assert_eq!(
            p.inbox.peek_all(),
            vec![list3(1, 2, 3), list3(4, 5, 6)],
            "both messages survive the switch + GC value-preserved, in arrival order"
        );
    }
}
