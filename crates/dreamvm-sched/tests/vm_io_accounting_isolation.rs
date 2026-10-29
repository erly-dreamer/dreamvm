#![cfg(feature = "beam")]

//! Per-VM ownership for `statistics(io)` host-I/O totals.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_port::{PortConfig, PortMessage};
use dreamvm_sched::{Scheduler, SchedulerId};
use dreamvm_term::{Pid as DreamPid, Port as DreamPort};

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

fn owner(scheduler: &Scheduler, id: u32) -> DreamPid {
    scheduler
        .vm_identity_domain()
        .mint_pid(id, 0)
        .expect("valid owner pid in scheduler domain")
}

// Consume actual output through the same selected FIFO used by the scheduler.
fn consume_output(scheduler: &mut Scheduler, port: &DreamPort, bytes: &[u8]) -> bool {
    scheduler
        .port_table_mut()
        .stage_selected_port_deliveries()
        .expect("stage original output");
    let mut found = false;
    loop {
        let (retired, completed) = {
            let table = scheduler.port_table_mut();
            let Some(front) = table.selected_port_delivery_front() else {
                break;
            };
            let read = front.is_read_episode();
            let live = !read
                || table
                    .prepare_selected_read_episode_front()
                    .expect("prepare original framing");
            if live {
                let front = table
                    .selected_port_delivery_front_mut()
                    .expect("same output front");
                let (actual_port, _, _, _, message) = front.parts();
                found |= actual_port == port
                    && matches!(message, PortMessage::Data(actual) if actual == bytes);
                if front.advance_read_episode() {
                    continue;
                }
            }
            (
                table
                    .take_selected_port_delivery_front()
                    .expect("same retired front"),
                live,
            )
        };
        let result = if completed {
            retired.retire_completed()
        } else {
            retired.retire()
        };
        result.unwrap_or_else(|incident| std::panic::resume_unwind(incident));
    }
    found
}

#[test]
fn alternating_vm_port_io_and_recreation_are_isolated() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let handle = runtime.handle().clone();
    let _runtime_context = handle.enter();

    let mut a = scheduler();
    let mut b = scheduler();
    let a_io = a.io_accounting();
    let b_io = b.io_accounting();
    assert!(!Arc::ptr_eq(&a_io, &b_io));
    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a_io, &sibling.io_accounting()));
    drop(sibling);

    let echo = PortConfig {
        program: "/bin/cat".to_string(),
        binary_mode: true,
        eof: true,
        ..Default::default()
    };
    let a_owner = owner(&a, 1);
    let a_port = a
        .port_table_mut()
        .open_port(&echo, a_owner, &handle)
        .expect("open /bin/cat for VM A");
    a.port_table_mut()
        .write(&a_port, b"alpha")
        .expect("write VM A port");

    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                if consume_output(&mut a, &a_port, b"alpha") {
                    break;
                }
            }
        })
        .await
        .expect("VM A cat output");
    });
    assert_eq!(a_io.totals(), (5, 5));
    assert_eq!(b_io.totals(), (0, 0));

    let output_only = PortConfig {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "printf beta".to_string()],
        binary_mode: true,
        eof: true,
        ..Default::default()
    };
    let b_owner = owner(&b, 2);
    let b_port = b
        .port_table_mut()
        .open_port(&output_only, b_owner, &handle)
        .expect("open output port for VM B");
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                if consume_output(&mut b, &b_port, b"beta") {
                    break;
                }
            }
        })
        .await
        .expect("VM B shell output");
    });
    assert_eq!(a_io.totals(), (5, 5));
    assert_eq!(b_io.totals(), (4, 0));

    drop(a);
    let recreated = scheduler();
    let recreated_io = recreated.io_accounting();
    assert!(!Arc::ptr_eq(&a_io, &recreated_io));
    assert_eq!(recreated_io.totals(), (0, 0));
}
