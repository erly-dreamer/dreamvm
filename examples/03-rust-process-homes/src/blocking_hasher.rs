//! The hasher: a supervised `Thread` process for blocking CPU work.
//!
//! Verifying and hashing a large file keeps a CPU busy for a long time, and
//! real code often calls a C library that blocks. Work like that would stall
//! DREAM's scheduler threads, so it runs in a `Thread` process, which owns one
//! OS thread for its lifetime.

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::{RestartType, SpawnError};

use crate::fiber_coordinator::COORDINATOR;
use crate::protocol::{CoordinatorMessage, DigestReport, VerifyDigest};

/// The registered name of the hasher.
pub const HASHER: &str = "digest_worker";

/// A supervised child entry for the hasher. `Transient` means the supervisor
/// replaces it after a crash.
pub fn hasher_child(node: Node) -> Child {
    Child::process(atom(HASHER), move || {
        let node = node.clone();
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            // Tell the coordinator this worker can take requests. The first
            // hasher starts before the coordinator exists, so this send may
            // find no one registered yet.
            let _ = ctx.send(COORDINATOR, CoordinatorMessage::HasherReady(ctx.self_pid()));

            while let Some(delivery) = ctx.recv::<VerifyDigest>() {
                if let Delivery::Call { msg, from } = delivery {
                    // A truncated file is a fault this worker does not try to
                    // recover from. It exits, and its supervisor starts a
                    // fresh worker.
                    if !msg.body.ends_with(b"%%EOF\n") {
                        return Err(ProcessExit::stop("corrupt_pdf"));
                    }
                    // Step 3: While this request is in flight, the hasher holds
                    // the only thread permit, so a second `Thread` process is
                    // refused at once instead of creating another OS thread.
                    let second_thread_refused_at = match try_spawn_second_thread(&node) {
                        Err(SpawnError::ThreadPoolSaturated { ceiling }) => Some(ceiling),
                        _ => None,
                    };
                    let digest = digest(&msg.body);
                    let report = DigestReport {
                        digest,
                        second_thread_refused_at,
                    };
                    let _ = ctx.reply(from, report);
                }
            }
            Ok(())
        })
        .registered(atom(HASHER))
        .init_timeout(Duration::from_secs(1))
    })
    .restart(RestartType::Transient)
}

/// FNV-1a, repeated to stand in for an expensive digest.
fn digest(body: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for _round in 0..2_000 {
        for byte in body {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn try_spawn_second_thread(node: &Node) -> Result<ProcessHandle, SpawnError> {
    node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        Ok(())
    }))
}
