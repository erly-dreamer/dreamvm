// M5 -- the raw R->R floor: what the VM fabric costs vs bare Rust.
//
// Modes (all print a checksum so the optimizer cannot elide the work):
//   oneshot   N       : N request/reply RTTs between two tokio tasks over an
//                       mpsc channel with a per-call oneshot reply. Body ~= 0.
//                       The honest "OTP-like R->R via channels, no VM" anchor.
//   oneshotbody N M    : same, but the responder runs the shared kernel M times
//                       before replying (native responder WITH a body).
//   fncall    N        : N calls to a non-inlined function doing one kernel step
//                       -- the bare-call / inline-apply floor.
//   body      N        : run the shared integer kernel N times, no channels, no
//                       tasks -- the per-iteration native body cost.
//
// Measure per-op by two-point subtraction (run N and 2N, subtract) so runtime
// init + thread spawn fall out. instructions:u is the verdict.

use std::env;
use std::hint::black_box;

// The shared kernel -- byte-identical semantics to the Erlang fixture:
//   acc = (acc*1000003 + k) band 16#FFFFFFFF
// Fixnum-range on both C BEAM and DREAM (fits 60 bits), a couple of native
// instructions here.
#[inline(always)]
fn kernel_step(acc: u64, k: u64) -> u64 {
    (acc.wrapping_mul(1_000_003).wrapping_add(k)) & 0xFFFF_FFFF
}

fn kernel(iters: u64) -> u64 {
    let mut acc: u64 = 0;
    let mut k = iters;
    while k > 0 {
        acc = kernel_step(acc, k);
        k -= 1;
    }
    acc
}

#[inline(never)]
fn one_call(x: u64) -> u64 {
    black_box(kernel_step(black_box(x), 7))
}

async fn oneshot_rtt(n: u64, body: u64) -> u64 {
    use tokio::sync::{mpsc, oneshot};
    let (tx, mut rx) = mpsc::channel::<(u64, oneshot::Sender<u64>)>(1);
    let responder = tokio::spawn(async move {
        while let Some((v, reply)) = rx.recv().await {
            let out = if body > 0 { v ^ kernel(body) } else { v.wrapping_add(1) };
            let _ = reply.send(out);
        }
    });
    let mut sum: u64 = 0;
    for i in 0..n {
        let (rtx, rrx) = oneshot::channel::<u64>();
        // send never blocks past the responder taking it; await the reply.
        if tx.send((i, rtx)).await.is_err() {
            break;
        }
        sum = sum.wrapping_add(rrx.await.unwrap_or(0));
    }
    drop(tx);
    let _ = responder.await;
    sum
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    let n: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let m: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);

    let checksum: u64 = match mode {
        "oneshot" => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .build()
                .unwrap();
            rt.block_on(oneshot_rtt(n, 0))
        }
        "oneshotbody" => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .build()
                .unwrap();
            rt.block_on(oneshot_rtt(n, m))
        }
        "fncall" => {
            let mut acc = 0u64;
            for _ in 0..n {
                acc = acc.wrapping_add(one_call(acc));
            }
            acc
        }
        "body" => kernel(n),
        _ => {
            eprintln!("usage: m5floor <oneshot|oneshotbody|fncall|body> N [M]");
            std::process::exit(2);
        }
    };
    // Force the work to be observable.
    println!("{}", black_box(checksum));
}
