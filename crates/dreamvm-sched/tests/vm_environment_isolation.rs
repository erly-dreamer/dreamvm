//! Per-VM environment ownership across scheduler siblings and child ports.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_port::{PortConfig, PortMessage};
use dreamvm_resources::env_store::EnvStore;
use dreamvm_sched::{Scheduler, SchedulerId};

const KEY: &str = "DREAMVM_TEST_PORT_VM_ENV_604f";

fn owner(scheduler: &Scheduler, id: u32) -> dreamvm_term::Pid {
    scheduler
        .vm_identity_domain()
        .mint_pid(id, 0)
        .expect("test port owner belongs to the scheduler VM")
}

fn scheduler(environment: Arc<EnvStore>) -> Scheduler {
    Scheduler::with_environment(AtomTable::default(), BifTable::new(), environment)
}

fn open_env_reader(scheduler: &mut Scheduler, owner_id: u32, handle: &tokio::runtime::Handle) {
    let config = PortConfig {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), format!("printf %s \"${KEY}\"")],
        binary_mode: true,
        eof: true,
        ..Default::default()
    };
    let owner = owner(scheduler, owner_id);
    scheduler
        .port_table_mut()
        .open_port(&config, owner, handle)
        .expect("open environment reader child");
}

async fn read_child_output(scheduler: &mut Scheduler) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            for (_, _, message) in scheduler.port_table_mut().drain_port_messages() {
                if let PortMessage::Data(bytes) = message {
                    return bytes;
                }
            }
        }
    })
    .await
    .expect("child output within one second")
}

#[test]
fn curated_environments_are_isolated_and_inherited_by_real_children() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let handle = runtime.handle().clone();
    let _runtime_context = handle.enter();

    let a_environment = Arc::new(EnvStore::from_pairs([(
        KEY.to_string(),
        "alpha".to_string(),
    )]));
    let b_environment = Arc::new(EnvStore::from_pairs([(
        KEY.to_string(),
        "beta".to_string(),
    )]));
    let mut a = scheduler(Arc::clone(&a_environment));
    let mut b = scheduler(Arc::clone(&b_environment));
    assert!(Arc::ptr_eq(&a.environment(), &a_environment));
    assert!(Arc::ptr_eq(&b.environment(), &b_environment));

    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a.environment(), &sibling.environment()));
    drop(sibling);

    open_env_reader(&mut a, 1, &handle);
    open_env_reader(&mut b, 2, &handle);
    let (a_output, b_output) = runtime
        .block_on(async { tokio::join!(read_child_output(&mut a), read_child_output(&mut b)) });
    assert_eq!(a_output, b"alpha");
    assert_eq!(b_output, b"beta");

    a_environment.put(KEY.to_string(), "alpha-2".to_string());
    assert_eq!(
        b_environment.get(KEY).as_deref(),
        Some(std::ffi::OsStr::new("beta"))
    );

    drop(a);
    let recreated_environment =
        Arc::new(EnvStore::from_pairs(std::iter::empty::<(String, String)>()));
    let recreated = scheduler(Arc::clone(&recreated_environment));
    assert!(!Arc::ptr_eq(&a_environment, &recreated.environment()));
    assert_eq!(recreated.environment().get(KEY), None);
    assert_eq!(
        b.environment().get(KEY).as_deref(),
        Some(std::ffi::OsStr::new("beta"))
    );
}
