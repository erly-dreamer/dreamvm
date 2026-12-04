// Criterion benchmark for the pending-reply correlation hot path of the
// `Rpc` state machine (`erly_dist::rpc`).
//
// `Rpc::on_event` takes its `DistEvent` by value, so the reply payload --
// the caller's RPC result, a term of arbitrary size -- moves into the
// pending entry instead of being deep-copied out of a borrow. Every reply
// on every connection goes through this path, which makes it the hottest
// place in the workspace where the distinction shows.
//
// The group walks one `call` -> `on_event` -> `poll` round trip at three
// payload sizes. What the numbers are for is their *shape*: the work is an
// alias-index lookup plus two `HashMap` operations regardless of what the
// reply carries, so all three rows land in the same few-hundred-nanosecond
// band. If a copy is ever reintroduced the two large rows separate from the
// small one by three orders of magnitude, which is what the pre-move
// implementation measured.
//
//   small  -- a bare atom reply (`erly@host`). The floor: state-machine
//             bookkeeping with a payload too small to copy measurably.
//   1mb    -- a 1 MiB binary, standing in for a compiled BEAM module or a
//             `file:read_file/1` result routed over `rpc:call/4`.
//   64k    -- a 65536-element list, standing in for a process/port listing
//             or any other large structural result. The worst case for a
//             deep copy: every element is a separate term the old code walked.
//
// The large payloads are rebuilt per iteration in `iter_batched`'s setup,
// which Criterion excludes from the measurement, and the routine hands the
// `Rpc` and the `Status` back so the payload's drop lands outside the timed
// region as well. `BatchSize::PerIteration` keeps a multi-megabyte setup
// allocation from being held live across a whole batch; the 64k row still
// carries a small residual from that allocation's page churn, which is
// allocator pressure and not per-element work -- shrinking the list by 16x
// removes the residual entirely without changing anything else.

//! Criterion benchmark for the `erly-dist::rpc` reply hot path.

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use erly_dist::rpc::{LocalCaller, PendingId, Rpc};
use erly_dist::{DistEvent, DistMessage};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn rpc() -> Rpc {
    let local =
        LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
            .expect("nonzero creation");
    Rpc::new(local, false)
}

/// Dig the caller alias out of the `{'$gen_call', {Pid, [alias|Mref]}, _}`
/// envelope `Rpc::call` emits, the same way the unit tests do.
fn extract_alias(msg: &DistMessage) -> Ref {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(top) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(from_with_alias) = &top[1] else {
        panic!("expected from-with-alias tuple");
    };
    let Term::List { tail, .. } = &from_with_alias[1] else {
        panic!("expected alias-tag improper list");
    };
    let Term::Reference(alias) = tail.as_ref() else {
        panic!("expected alias reference in the list tail");
    };
    alias.clone()
}

/// The inbound `{[alias|Mref], Reply}` signal the peer's `rex` sends back.
fn reply_event(target: &Pid, alias: &Ref, reply: Term) -> DistEvent {
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::Send {
        to: target.clone(),
        message: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

/// Register a pending call and build the reply event that resolves it.
fn pending_with_reply(reply: Term) -> (Rpc, PendingId, DistEvent) {
    let mut r = rpc();
    let (id, outbound) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&outbound);
    let event = reply_event(&r.self_pid().clone(), &alias, reply);
    (r, id, event)
}

fn bench_reply_path(c: &mut Criterion) {
    let beam_bytes: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let elements: Vec<Term> = (0..65_536)
        .map(|i| Term::SmallInteger((i % 256) as u8))
        .collect();

    let mut group = c.benchmark_group("reply_path");

    for (label, payload) in [
        ("small", Term::Atom(Atom::known("erly@host"))),
        ("1mb_binary", Term::Binary(beam_bytes)),
        (
            "64k_list",
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            },
        ),
    ] {
        group.bench_function(BenchmarkId::new("on_event_then_poll", label), |b| {
            b.iter_batched(
                || pending_with_reply(payload.clone()),
                |(mut r, id, event)| {
                    let matched = r.on_event(std::hint::black_box(event));
                    let status = r.poll(id);
                    // Hand `r` and `status` back so their drops -- which
                    // reclaim the payload -- fall outside the timed region.
                    (r, matched, status)
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_reply_path);
criterion_main!(benches);
