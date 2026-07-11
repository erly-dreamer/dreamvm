//! examples/twin_service.rs -- a Home-1 (erly-hosted) gen_server twin, written
//! against the callback trait. RAW (pre-sugar) pass, to feel the callback tier
//! and let friction name the sugar. Compiles via `cargo build --example
//! twin_service`.
//!
//! The twin validates zones and quotes prices -- the peer the planner calls.

use dreamvm_native::demo::{GetQuote, Quote, Validate};
use dreamvm_native::*;

// --- the twin's call protocol (hand-rolled decode; stands in for the derive) -
enum TwinCall {
    Validate(Validate),
    Quote(GetQuote),
}
impl Decode for TwinCall {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

// FRICTION S1: each request shape needs a hand-written `impl Request`. Here the
// twin re-uses demo's Validate/GetQuote which already have them; but a fresh
// service defines these by hand, once per call shape:
//   impl Request for Validate { type Reply = bool; }   // (in demo)
//   impl Request for GetQuote { type Reply = Quote; }   // (in demo)

enum TwinCast {
    Warm,
}
impl Decode for TwinCast {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

struct Twin {
    served: u64,
    warm: bool,
}

impl Service for Twin {
    const NAME: &'static str = "skutter_twin"; // S6: one source of truth for the name

    type State = Twin;
    type Call = TwinCall;
    type Cast = TwinCast;

    fn init(_env: &mut Env<'_, NoSuspend>) -> InitResult<Twin> {
        // {ok, State, {continue, warmup}} -- exercise the Continue handshake.
        InitResult::Continue(
            Twin { served: 0, warm: false },
            Continue(todo!("warmup token")),
        )
    }

    fn handle_call(
        state: &mut Twin,
        msg: TwinCall,
        from: ReplyTo,
        env: &mut Env<'_, NoSuspend>,
    ) -> Flow {
        state.served += 1;
        match msg {
            TwinCall::Validate(v) => {
                let ok = v.zone < 100;
                // reply on a NoSuspend env -- pole-generic reply (walk-caught fix).
                let _ = from.reply(env, ok);
            }
            TwinCall::Quote(q) => {
                let _ = from.reply(env, Quote { price: q.sku * 10 });
            }
        }
        Flow::NoReply
    }

    fn handle_cast(state: &mut Twin, msg: TwinCast, _env: &mut Env<'_, NoSuspend>) -> Flow {
        match msg {
            TwinCast::Warm => {
                state.warm = true;
                // S2 (callback tier): idle-timeout via {noreply, State, Timeout}.
                Flow::NoReplyTimeout(Millis(30_000))
            }
        }
    }

    fn handle_info(_state: &mut Twin, _msg: OwnedTerm, _env: &mut Env<'_, NoSuspend>) -> Flow {
        Flow::NoReply
    }

    fn handle_continue(state: &mut Twin, _cont: Continue, _env: &mut Env<'_, NoSuspend>) -> Flow {
        // warmup work here, then idle
        state.warm = true;
        Flow::NoReply
    }

    fn terminate(_state: &mut Twin, reason: &ExitReason, _env: &mut Env<'_, NoSuspend>) {
        // FRICTION S5: constructing exit reasons -- ExitReason::shutdown("..") is
        // fine here; the bail-in-a-callback path is where a macro might earn its
        // keep (see the fiber signer paths).
        let _ = reason;
    }
}

fn main() {}
