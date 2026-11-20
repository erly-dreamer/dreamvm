//! An async typed initializer that misses its deadline releases the provisional process.

use std::time::Duration;

use dreamvm_host_runtime::{
    NoMessage, ServiceSpec, ShutdownOutcome, SpawnError, TypedGenServer, Vm, VmConfig,
};

struct Slow;

impl TypedGenServer for Slow {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[test]
fn async_init_timeout_releases_the_pid_and_name() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let error = node
        .spawn_service_blocking(
            ServiceSpec::typed_async_with_init_timeout(
                |_ctx| {
                    Box::pin(async {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Slow
                    })
                },
                Duration::from_millis(50),
            )
            .named("slow_init"),
        )
        .expect_err("the initializer misses its deadline");
    assert!(
        matches!(error, SpawnError::InitTimeout { timeout } if timeout == Duration::from_millis(50)),
        "{error:?}"
    );
    assert!(node.whereis("slow_init").is_none(), "the name is released");

    // Within the deadline the same constructor starts normally.
    node.spawn_service_blocking(
        ServiceSpec::typed_async_with_init_timeout(
            |_ctx| Box::pin(async { Slow }),
            Duration::from_secs(5),
        )
        .named("quick_init"),
    )
    .expect("a prompt initializer starts");
    let quick = node.whereis("quick_init").expect("registered");
    assert!(quick.exit("shutdown"));
    drop(quick);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
