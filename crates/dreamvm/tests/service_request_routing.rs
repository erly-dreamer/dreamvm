//! Routing of derived map and Elixir struct requests through typed services.

#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::{AsyncHandleCall, SerializedServiceContext, async_calls};

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Lookup {
    id: i64,
}

#[derive(Encode, Decode, Request)]
#[term(elixir_struct = "Routing.Lookup")]
#[reply(i64)]
struct ElixirLookup {
    id: i64,
}

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Update {
    id: i64,
    value: i64,
}

macro_rules! routes {
    ($service:ident, $calls:ty) => {
        struct $service;

        impl TypedGenServer for $service {
            type Calls = $calls;
            type Cast = NoMessage;
            type Info = NoMessage;
        }

        impl HandleCall<Lookup> for $service {
            fn handle_call(
                &mut self,
                req: Lookup,
                _: &mut ServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(req.id)
            }
        }

        impl HandleCall<ElixirLookup> for $service {
            fn handle_call(
                &mut self,
                req: ElixirLookup,
                _: &mut ServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(-req.id)
            }
        }

        impl HandleCall<Update> for $service {
            fn handle_call(
                &mut self,
                req: Update,
                _: &mut ServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(req.value)
            }
        }

        impl AsyncHandleCall<Lookup> for $service {
            async fn handle_call(
                &mut self,
                req: Lookup,
                _: &mut SerializedServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(req.id)
            }
        }

        impl AsyncHandleCall<ElixirLookup> for $service {
            async fn handle_call(
                &mut self,
                req: ElixirLookup,
                _: &mut SerializedServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(-req.id)
            }
        }

        impl AsyncHandleCall<Update> for $service {
            async fn handle_call(
                &mut self,
                req: Update,
                _: &mut SerializedServiceContext<'_>,
            ) -> TypedCallReply<i64, Self> {
                TypedCallReply::Reply(req.value)
            }
        }
    };
}

routes!(LookupFirst, calls!(Lookup, Update, ElixirLookup));
routes!(ElixirLookupFirst, calls!(ElixirLookup, Update, Lookup));
routes!(AsyncLookupFirst, async_calls!(Lookup, Update, ElixirLookup));
routes!(
    AsyncElixirLookupFirst,
    async_calls!(ElixirLookup, Update, Lookup)
);

#[test]
fn calls_route_map_and_elixir_struct_requests_in_either_order() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(2);
    for spec in [
        ServiceSpec::typed(|| LookupFirst),
        ServiceSpec::typed(|| ElixirLookupFirst),
        ServiceSpec::typed(|| AsyncLookupFirst),
        ServiceSpec::typed(|| AsyncElixirLookupFirst),
    ] {
        let handle = node.spawn_service_blocking(spec).expect("service starts");
        assert_eq!(
            handle
                .call_blocking(Update { id: 1, value: 42 }, timeout)
                .unwrap(),
            42
        );
        assert_eq!(handle.call_blocking(Lookup { id: 1 }, timeout).unwrap(), 1);
        assert_eq!(
            handle
                .call_blocking(ElixirLookup { id: 1 }, timeout)
                .unwrap(),
            -1
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
