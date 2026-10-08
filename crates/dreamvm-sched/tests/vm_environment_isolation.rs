//! Per-VM environment ownership across scheduler siblings and child ports.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_port::PortConfig;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::env_store::EnvStore;
use dreamvm_sched::{Scheduler, SchedulerId};

const KEY: &str = "DREAMVM_TEST_PORT_VM_ENV_604f";

fn scheduler(environment: Arc<EnvStore>) -> Scheduler {
    Scheduler::with_environment(AtomTable::default(), BifTable::new(), environment)
        .expect("qualified test VM clock")
}

fn open_env_reader(
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) -> (dreamvm_term::Pid, dreamvm_term::Port) {
    let config = PortConfig {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), format!("printf %s \"${KEY}\"")],
        binary_mode: true,
        eof: true,
        ..Default::default()
    };
    let owner = scheduler.test_admit_resident(SpawnOpts::default());
    let port = scheduler
        .port_table_mut()
        .open_port(&config, owner.clone(), handle)
        .expect("open environment reader child");
    (owner, port)
}

async fn read_child_output(
    scheduler: &mut Scheduler,
    owner: &dreamvm_term::Pid,
    port: &dreamvm_term::Port,
) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = scheduler.run_one();
            for _ in 0..64 {
                let message = match scheduler.test_take_mailbox_message(owner) {
                    Ok(Some(message)) => message,
                    Ok(None) => break,
                    Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
                    )) => continue,
                    Err(failure) => panic!("child output detach failed: {failure:?}"),
                };
                let message = dreamvm_etf::owned_to_etf(message).expect("project child output");
                if let erly_etf::Term::Tuple(fields) = &message
                    && fields.len() == 2
                    && fields[0] == erly_etf::Term::Port(port.to_erly())
                    && let erly_etf::Term::Tuple(payload) = &fields[1]
                    && payload.len() == 2
                    && payload[0] == erly_etf::Term::Atom(erly_symbols::Atom::known("data"))
                    && let erly_etf::Term::Binary(bytes) = &payload[1]
                {
                    return bytes.clone();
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

    let (a_owner, a_port) = open_env_reader(&mut a, &handle);
    let (b_owner, b_port) = open_env_reader(&mut b, &handle);
    let (a_output, b_output) = runtime.block_on(async {
        tokio::join!(
            read_child_output(&mut a, &a_owner, &a_port),
            read_child_output(&mut b, &b_owner, &b_port)
        )
    });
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
