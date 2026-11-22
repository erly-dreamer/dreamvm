#![forbid(unsafe_code)]
//! A public SDK consumer keeps ordinary command names through a real call.

use std::time::Duration;

use dreamvm_native::prelude::*;

#[derive(Clone, Debug, PartialEq, Encode, Decode, Request)]
#[reply(Command)]
enum Command {
    Start {
        operation: String,
    },
    Init,
    Done {
        ok: bool,
    },
    TupleTag(u64),
    Terminal,
    Variant0(bool),
    #[term(tuple)]
    Finish {
        value: u64,
    },
}

struct Echo;

impl TypedGenServer for Echo {
    type Calls = Command;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Command> for Echo {
    fn handle_call(
        &mut self,
        request: Command,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Command, Self> {
        TypedCallReply::Reply(request)
    }
}

#[test]
fn facade_enum_commands_roundtrip_through_the_actual_native_service() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
    let service = vm
        .node()
        .spawn_typed_gen_server_blocking(Echo)
        .expect("start echo");
    for command in [
        Command::Start {
            operation: "profile <&> quoted \"name\"".into(),
        },
        Command::Init,
        Command::Done { ok: true },
        Command::TupleTag(u64::MAX),
        Command::Terminal,
        Command::Variant0(true),
        Command::Finish { value: 42 },
    ] {
        assert_eq!(
            service
                .call_blocking(command.clone(), Duration::from_secs(2))
                .expect("native command roundtrip"),
            command
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
