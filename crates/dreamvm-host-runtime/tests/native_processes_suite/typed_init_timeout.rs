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
            ServiceSpec::builder_async(|_ctx| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Slow
            })
            .init_timeout(Duration::from_millis(50))
            .build()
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
        ServiceSpec::builder_async(|_ctx| async { Slow })
            .init_timeout(Duration::from_secs(5))
            .build()
            .named("quick_init"),
    )
    .expect("a prompt initializer starts");
    let quick = node.whereis("quick_init").expect("registered");
    assert!(quick.exit("shutdown"));
    drop(quick);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn retained_init_context_expires_and_failed_service_revokes_owner() {
    use dreamvm_resources::{CoreResource, NifResource, OnOwnerDown, ResourceOwnerError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    struct Tracked(Arc<AtomicUsize>);
    static LIVE: AtomicUsize = AtomicUsize::new(0);

    impl NifResource for Tracked {
        const RESOURCE_NAME: &'static str = "test::service_init_owner";
        fn live_count() -> &'static AtomicUsize {
            &LIVE
        }
    }

    impl OnOwnerDown for Tracked {
        fn on_owner_down(&self, _: erly_symbols::Pid) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
    let node = vm.node();
    let hits = Arc::new(AtomicUsize::new(0));
    for case in 0..4 {
        let (tx, rx) = mpsc::channel();
        let hits_for_init = Arc::clone(&hits);
        let spec = ServiceSpec::builder_async(move |ctx| {
            let tx = tx.clone();
            let hits = Arc::clone(&hits_for_init);
            async move {
                let owner = ctx.resource_owner().unwrap().clone();
                let resource = CoreResource::new_owned(Tracked(hits), &owner).unwrap();
                tx.send((ctx, owner, resource)).ok().unwrap();
                match case {
                    0 => Ok(Slow),
                    1 => Err(dreamvm_host_runtime::atom("init_error")),
                    2 => panic!("init panic"),
                    _ => std::future::pending().await,
                }
            }
        })
        .init_timeout(if case == 3 {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(2)
        })
        .named("init_context_service")
        .build();
        let result = node.spawn_service_blocking(spec);
        let (ctx, owner, _resource) = rx.try_recv().expect("initializer ran");
        assert!(ctx.pid().is_err());
        assert!(ctx.node().is_err());
        assert!(ctx.resource_owner().is_err());
        match case {
            0 => {
                let handle = result.expect("service starts");
                assert!(CoreResource::new_owned(Tracked(Arc::clone(&hits)), &owner).is_ok());
                assert_eq!(hits.load(Ordering::Acquire), 0);
                assert!(handle.exit("shutdown"));
                assert!(handle.wait_timeout_blocking(Duration::from_secs(2)).is_ok());
            }
            1 => assert!(matches!(result, Err(SpawnError::InitFailed { .. }))),
            2 => assert!(matches!(result, Err(SpawnError::FactoryPanicked { .. }))),
            _ => assert!(matches!(result, Err(SpawnError::InitTimeout { .. }))),
        }
        if case > 0 {
            assert!(node.whereis("init_context_service").is_none());
            assert!(matches!(
                CoreResource::new_owned(Tracked(Arc::clone(&hits)), &owner),
                Err(ResourceOwnerError::OwnerDead)
            ));
        }
    }
    assert_eq!(hits.load(Ordering::Acquire), 4);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
