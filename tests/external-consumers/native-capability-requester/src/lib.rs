//! One-dependency consumer for DREAM's native process capability.

use sdk::prelude::*;

/// Build a native-only configuration through the renamed public facade.
pub fn config() -> VmConfig {
    VmConfig::new()
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Pong)]
pub struct Ping {
    pub sequence: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
pub struct Pong {
    pub sequence: u64,
}

pub struct Echo;

impl TypedGenServer for Echo {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Ping> for Echo {
    fn handle_call(&mut self, request: Ping) -> TypedCallReply<Pong> {
        TypedCallReply::Reply(Pong {
            sequence: request.sequence,
        })
    }
}

/// Construct every native receive-loop home through the facade.
pub fn process_specs() {
    let _async = ProcessSpec::async_task(|ctx| async move {
        let _owner_pid = ctx.resource_owner().pid();
        Ok(())
    });
    let _thread = ProcessSpec::thread(|ctx| {
        let _owner_pid = ctx.resource_owner().pid();
        Ok(())
    });
    let _fiber = ProcessSpec::fiber(|fiber| {
        let _owner_pid = fiber.resource_owner().pid();
        Ok(())
    });
    let _named = ProcessSpec::async_task(|_ctx| async { Ok(()) })
        .registered(atom("native_async"));
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sdk::process::{CallError, NodeDestError, RegisteredNameOwner, SpawnError};

    use super::*;

    #[test]
    fn native_only_vms_keep_equal_pids_in_separate_scopes() {
        let first = Vm::start_blocking(VmConfig::new()).expect("start first native VM");
        let second = Vm::start_blocking(VmConfig::new()).expect("start second native VM");
        let first_echo = first
            .node()
            .spawn_typed_gen_server_blocking(Echo)
            .expect("start first echo service");
        let second_echo = second
            .node()
            .spawn_named_typed_gen_server_blocking(atom("echo"), Echo)
            .expect("start second echo service");
        let duplicate = second
            .node()
            .spawn_named_typed_gen_server_blocking(atom("echo"), Echo)
            .expect_err("typed services expose registered-name collisions");
        assert!(matches!(
            duplicate,
            SpawnError::AlreadyStarted {
                name,
                existing: RegisteredNameOwner::Pid(pid),
            } if name == atom("echo") && pid == *second_echo.pid()
        ));

        assert_eq!(first_echo.pid(), second_echo.pid());
        assert_eq!(
            first_echo
                .call_blocking(Ping { sequence: 1 }, Duration::from_secs(2))
                .expect("call first service"),
            Pong { sequence: 1 }
        );
        assert_eq!(
            second_echo
                .call_blocking(Ping { sequence: 2 }, Duration::from_secs(2))
                .expect("call second service"),
            Pong { sequence: 2 }
        );

        let cross_vm: Result<Pong, CallError> = second.node().call_blocking(
            &first_echo,
            Ping { sequence: 3 },
            Duration::from_secs(2),
        );
        assert!(matches!(
            cross_vm,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));

        assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(
            second_echo
                .call_blocking(Ping { sequence: 4 }, Duration::from_secs(2))
                .expect("second VM remains live"),
            Pong { sequence: 4 }
        );
        assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn named_process_collisions_expose_the_existing_owner() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let name = atom("one_owner");
        let first = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::async_task(|mut ctx| async move {
                    let _ = ctx.recv::<Ping>().await;
                    Ok(())
                })
                .registered(name.clone()),
            )
            .expect("start first named process");

        let error = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::async_task(|_ctx| async { Ok(()) }).registered(name.clone()),
            )
            .expect_err("the same registered name cannot be started twice");

        assert!(matches!(
            error,
            SpawnError::AlreadyStarted {
                name: conflicting,
                existing: RegisteredNameOwner::Pid(pid),
            } if conflicting == name && pid == *first.pid()
        ));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
