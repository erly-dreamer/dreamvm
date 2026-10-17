//! A raw gen_server survives cast and info payloads it cannot see as ETF.
//!
//! A native resource handle has no external-term form, so the raw callback API
//! cannot represent a message carrying one. Any process can send such a
//! message to a registered service; it must not take the service down.

use std::time::Duration;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, GenServer};
use dreamvm_host_runtime::{ServiceSpec, ShutdownOutcome, Vm, VmConfig};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_resources::Resource;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

struct Handle;

/// Counts the casts and infos that reached its callbacks.
struct Counter;

impl GenServer for Counter {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(state as i32), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state: state + 1 }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state: state + 1 }
    }
}

#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct Seen {}

#[test]
fn resource_payloads_do_not_crash_the_service() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded boot");
    let counter = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<Counter>(EtfTerm::Nil)
                .registered(Atom::from_utf8(b"resource_counter").unwrap()),
        )
        .expect("spawn counter");

    counter
        .cast_blocking(Resource::new_unregistered(Handle))
        .expect("cast resource");
    counter
        .send_blocking(Resource::new_unregistered(Handle))
        .expect("send resource");
    counter
        .cast_blocking(Atom::from_utf8(b"plain_cast").unwrap())
        .expect("cast atom");
    counter
        .send_blocking(Atom::from_utf8(b"plain_info").unwrap())
        .expect("send atom");

    let seen = counter
        .call_blocking(Seen {}, Duration::from_secs(5))
        .expect("the service is still alive");
    assert_eq!(seen, 2, "only the convertible messages reach callbacks");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
