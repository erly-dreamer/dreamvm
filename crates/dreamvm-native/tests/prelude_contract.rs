// Caller-created async bodies prove Send through the canonical Fragment and
// resident effect graph, matching the owning host-runtime compiler budget.
#![recursion_limit = "256"]

//! Compile-time contract for the small application prelude.
//!
//! This test is built with both the default and `native-processes` feature
//! sets. Specialist APIs belong in named modules and are covered by the
//! external consumer fixture.

#![allow(dead_code)]

use dreamvm_native::process::SelectedNativeExitSource as ProcessExitReason;
use dreamvm_native::process::ServiceContext as SvcCtx;

use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Encode)]
struct Payload {
    bytes: Bytes,
    dynamic: OwnedTerm,
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Pong)]
struct Ping {
    sequence: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Pong {
    sequence: u64,
}

struct Echo;

impl TypedGenServer for Echo {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Echo {
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong, Self> {
        TypedCallReply::Reply(Pong {
            sequence: request.sequence,
        })
    }
}

fn process_body() {
    let _spec = ProcessSpec::async_task(|mut ctx| async move {
        while let Some(delivery) = ctx.recv::<Ping>().await {
            if let Delivery::Call { msg, from } = delivery {
                let _ = ctx.reply(
                    from,
                    Pong {
                        sequence: msg.sequence,
                    },
                );
            }
        }
        Err(ProcessExitReason::stop("mailbox_closed".to_owned()))
    })
    .registered(Atom::known("prelude_contract"));
}

fn host_handles(
    _vm: Vm,
    _config: VmConfig,
    _atom_limit: AtomLimit,
    _outcome: ShutdownOutcome,
    _node: Node,
    _process: ProcessHandle,
    _pid: Pid,
) {
}
