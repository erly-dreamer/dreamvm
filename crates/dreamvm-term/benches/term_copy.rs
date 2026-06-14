// Criterion benchmark for the per-message term-copy cost -- the Gate-2
// messaging lever.
//
// `Term::copy_into` is the cross-boundary deep copy a message send pays into the
// receiver's arena (OTP's `copy_object_x` / `copy_struct`,
// `erts/emulator/beam/copy.c`). Message-passing workloads (ring, gen_server)
// pay this copy on EVERY send, so the per-shape cost here is a direct lever on
// those workloads.
//
// Run the shipped copying-collector path with:
//   cargo bench -p dreamvm-term --bench term_copy --features unsafe-arena
//
// The default (no feature) measures the RAII path where `copy_into` is
// behaviourally `clone`; both are interesting before/after instruments.
//
// Shapes mirror real message payloads:
//   immediate      -- a bare small int (gen_server reply tokens, counters).
//   small_tuple    -- {atom, int} (a tagged 2-tuple, the gen_server call shape).
//   gen_server_msg -- {'$gen_call', {Pid, Ref}, Payload} approximation.
//   cons_list_N    -- a proper list of N small ints (iolist-ish payloads).
//   nested         -- a tuple of two short lists (a structured record).
//   binary         -- a 64-byte binary (a typical small packet body).

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_term::{Arena, Term};

fn small_int() -> Term {
    Term::int(42)
}

fn small_tuple() -> Term {
    Term::tuple(vec![Term::int(1), Term::int(2)])
}

// {Ref-ish-int, From-pid-ish-int, Payload-tuple} -- a 3-element call message.
fn gen_server_msg() -> Term {
    Term::tuple(vec![
        Term::int(1001),
        Term::int(2002),
        Term::tuple(vec![Term::int(7), Term::int(8), Term::int(9)]),
    ])
}

fn cons_list(n: usize) -> Term {
    let mut t = Term::nil();
    for i in (0..n).rev() {
        t = Term::cons(Term::int(i as i64), t);
    }
    t
}

fn nested() -> Term {
    Term::tuple(vec![cons_list(8), cons_list(8)])
}

fn small_binary() -> Term {
    Term::binary(vec![0xABu8; 64])
}

fn bench_copy(c: &mut Criterion) {
    let mut group = c.benchmark_group("copy_into");

    let scalars: &[(&str, Term)] = &[
        ("immediate", small_int()),
        ("small_tuple", small_tuple()),
        ("gen_server_msg", gen_server_msg()),
        ("nested", nested()),
        ("binary64", small_binary()),
    ];

    for (name, term) in scalars {
        group.bench_function(*name, |b| {
            b.iter(|| {
                let mut dest = Arena::current();
                black_box(black_box(term).copy_into(&mut dest))
            });
        });
    }

    for &n in &[8usize, 64, 256] {
        let list = cons_list(n);
        group.bench_with_input(BenchmarkId::new("cons_list", n), &list, |b, list| {
            b.iter(|| {
                let mut dest = Arena::current();
                black_box(black_box(list).copy_into(&mut dest))
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_copy);
criterion_main!(benches);
