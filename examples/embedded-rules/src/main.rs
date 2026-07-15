use std::io;
use std::time::Duration;

use dreamvm_native::prelude::*;
use dreamvm_native::embed::{
    ApplicationBundle, ApplicationBundleError, EmbeddedApplication, RuntimeBundle,
};
use dreamvm_native::imports::beam_module;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Discounted)]
struct ApplyDiscount {
    subtotal: u64,
    credits: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Discounted {
    net: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Quote {
    net: u64,
    service_fee: u64,
    total: u64,
}

#[beam_module("order_rules")]
mod order_rules {
    /// Calculate an order quote through the bundled Erlang rules module.
    #[import]
    pub fn quote(subtotal: u64, credits: u64) -> Quote;
}

struct DiscountRules;

impl TypedGenServer for DiscountRules {
    type Calls = ApplyDiscount;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<ApplyDiscount> for DiscountRules {
    fn handle_call(&mut self, request: ApplyDiscount) -> TypedCallReply<Discounted> {
        TypedCallReply::Reply(Discounted {
            net: request.subtotal.saturating_sub(request.credits),
        })
    }
}

fn application_bundle() -> Result<ApplicationBundle, ApplicationBundleError> {
    let application = EmbeddedApplication::from_zip_bytes(
        "embedded_rules",
        "0.1.0",
        include_bytes!(concat!(env!("OUT_DIR"), "/embedded_rules.zip")).as_slice(),
    )?;
    ApplicationBundle::new([application])
}

fn run() -> Result<Quote, Box<dyn std::error::Error>> {
    let runtime = RuntimeBundle::minimal(application_bundle()?);
    let dream = Dream::start_blocking(DreamConfig::new().runtime_bundle(runtime))?;
    let node = dream.node();

    // BEAM code sees this as an ordinary registered gen_server. The derive
    // attributes keep its request and reply tuples typed on the Rust side.
    let name = Atom::known("discount_rules");
    let _rules = node.spawn_typed_gen_server_blocking(name, DiscountRules)?;

    // build.rs compiled and packed the Erlang application. The generated
    // import gives its stable MFA an ordinary Rust signature.
    let quote = order_rules::quote(node, 120, 20, Duration::from_secs(2))?;

    let shutdown = dream.stop_blocking();
    if shutdown != ShutdownOutcome::Drained {
        return Err(
            io::Error::other(format!("DREAM did not shut down cleanly: {shutdown:?}")).into(),
        );
    }
    Ok(quote)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let quote = run()?;
    println!(
        "quote: net={} service_fee={} total={}",
        quote.net, quote.service_fee, quote.total
    );
    Ok(())
}
