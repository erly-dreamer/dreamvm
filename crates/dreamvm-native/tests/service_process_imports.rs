//! A typed service runs `#[import(process)]` calls as its own process: the
//! BEAM code shares the service's process dictionary, the caller waits for
//! the reply the resume callback decides, and later messages wait their turn.

use std::time::Duration;

use dreamvm_native::codec::OwnedTerm;
use dreamvm_native::imports::{ImportError, beam_module};
use dreamvm_native::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(5);

#[beam_module("erlang")]
mod process_erlang {
    #[import(process)]
    pub fn put(key: Atom, value: i64) -> OwnedTerm;

    #[import(process)]
    pub fn get(key: Atom) -> OwnedTerm;
}

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Recorded;

#[derive(Encode, Decode)]
struct Record(i64);

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Deferred;

struct Recorder {
    node: Node,
}

impl TypedGenServer for Recorder {
    type Calls = calls![Recorded, Deferred];
    type Cast = Record;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        record: Record,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let put = process_erlang::put_prepare(context, atom("recorded"), record.0)
            .expect("a live service prepares the import");
        TypedAction::import(put, |_, previous: Result<OwnedTerm, ImportError>, _| {
            previous.expect("put/2 returns the previous value");
            TypedAction::Continue
        })
    }
}

impl HandleCall<Recorded> for Recorder {
    fn handle_call(
        &mut self,
        _: Recorded,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let prepared =
            process_erlang::get_prepare(context, atom("recorded")).expect("prepare get/1");
        TypedCallReply::import(prepared, |_, value, _| {
            let value = value.expect("get/1 returns the stored value");
            TypedCallReply::Reply(value.decode::<i64>().expect("an integer was stored"))
        })
    }
}

impl HandleCall<Deferred> for Recorder {
    fn handle_call(
        &mut self,
        _: Deferred,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        // The route keeps the caller's boxed `[alias | Ref]` tag.
        let to = context.take_reply_to().expect("a call has a reply route");
        self.node.reply(to, 7_i64).expect("deferred reply");
        TypedCallReply::NoReply
    }
}

#[test]
fn typed_callbacks_import_as_the_service_process() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || Recorder { node: node.clone() }))
        .expect("service starts");

    // The cast's import runs before the call that follows it reads the
    // service's dictionary.
    service.cast_blocking(Record(42)).expect("cast");
    assert_eq!(service.call_blocking(Recorded, TIMEOUT).expect("call"), 42);
    assert_eq!(
        service
            .call_blocking(Deferred, TIMEOUT)
            .expect("deferred call"),
        7
    );
    let _ = vm.stop_blocking();
}
