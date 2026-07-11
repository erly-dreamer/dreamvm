//! examples/planner.rs -- a Tokenboard-planner-shaped fiber process written
//! against the FINAL v0.8 interop surface, end to end. This is the "skutter
//! walk": drive the real API and see how it reads.
//!
//! It COMPILES against the skeleton (`cargo build --example planner`); it is
//! never run (the skeleton bodies are `todo!()`). Exercises, in one process:
//!   - a recv loop over a protocol enum (classified once at receive),
//!   - `env.call` into an Elixir/Rust twin (indistinguishable),
//!   - a typed import call shape (`#[beam_module]`-style),
//!   - scatter-gather via `call_nb` + `recv_refs`,
//!   - a `From` stashed and replied to later (the defer discipline),
//!   - process state as plain `!Send` locals,
//!   - exit via `?` (let-it-crash).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dreamvm_native::demo::rules; // the expansion of #[beam_module("Elixir.Skutter.Rules")]
use dreamvm_native::demo::{GetQuote, Quote, Validate};
use dreamvm_native::*;

// --- the planner's wire protocol (hand-rolled stand-in for the derive) ------

struct PlanRequest {
    zone: u32,
}
impl Decode for PlanRequest {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

struct Reroute {
    zone: u32,
}
impl Decode for Reroute {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

enum Planner {
    Plan(PlanRequest),
    Reroute(Reroute),
    Drain,
}
impl Decode for Planner {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

// The reply we hand back to callers (must Encode -- it goes on the wire).
struct RoutePlan {
    hops: u32,
}
impl Encode for RoutePlan {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}

// --- the fiber body ---------------------------------------------------------

fn spawn_planner(twin: Pid, peers: Vec<Pid>) -> ProcessSpec {
    ProcessSpec::sync("skutter_planner", move |fib: &mut Fiber<'_>| -> Result<(), ExitReason> {
        // Process state as plain !Send locals. Never captured (the closure must
        // be Send to reach its scheduler); created here, lives in the fiber.
        let cache: Rc<RefCell<HashMap<u32, u32>>> = Rc::new(RefCell::new(HashMap::new()));
        let mut deferred: Vec<(ReplyTo, Vec<PendingReply<Quote>>)> = Vec::new();

        // Opt in to cluster churn as mail -- one loop for everything (E1: fib.* deref).
        fib.monitor_nodes()?;

        loop {
            match fib.recv::<Planner>() {
                // Flat destructure (E2 rejected): classify + match payload in one arm.
                // A gen_call from Elixir OR a Rust-tier .call() -- same arm.
                Delivery::Call { msg: Planner::Plan(req), from } => {
                    // Typed import: reads like a function call; ImportError -> ExitReason via ?.
                    let policy = rules::corridor_policy(fib.env(), req.zone)?;

                    // Call the twin (Elixir, Erlang, or Rust -- can't tell). E1 deref.
                    if !fib.call(twin, Validate { zone: req.zone })? {
                        return Err(ExitReason::shutdown("zone_rejected"));
                    }

                    // Scatter-gather: fan a quote request to all peers, non-blocking,
                    // then stash the reply cap and return to the loop (reentrancy law).
                    let pending: Vec<PendingReply<Quote>> = peers
                        .iter()
                        .map(|p| fib.call_nb(*p, GetQuote { sku: req.zone }))
                        .collect();
                    cache.borrow_mut().insert(req.zone, policy.max_speed);
                    deferred.push((from, pending));
                }

                Delivery::Call { msg: Planner::Drain, from } => {
                    // Drain-at-shutdown: answer any deferred callers we can, then stop.
                    for (waiting, pends) in deferred.drain(..) {
                        let refs: Vec<Ref> = pends.iter().map(|p| p.reply_ref).collect();
                        let _first = fib.recv_refs(&refs, Deadline::ms(250))?;
                        waiting.reply(fib.env(), RoutePlan { hops: refs.len() as u32 })?;
                    }
                    from.reply(fib.env(), RoutePlan { hops: 0 })?;
                    return Ok(()); // exit normal
                }

                // A cast: fire-and-forget control.
                Delivery::Cast(Planner::Reroute(r)) => {
                    cache.borrow_mut().remove(&r.zone);
                }

                // Cluster churn arrived as a message -- reroute around the dead node.
                Delivery::NodeDown(_node, _info) => {
                    cache.borrow_mut().clear();
                }

                // The mandatory open-world arm: anything that decoded as none of ours.
                Delivery::Foreign(_raw) => { /* log_unexpected */ }

                _ => {}
            }
        }
    })
}

fn main() {}
