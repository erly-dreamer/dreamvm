//! Host-success backing refusal retains the original Home reply and source.
use super::*;
use dreamvm_node_substrate::selected_port_home::{
    SelectedPortCommandExecution, SelectedPortHomeCall, SelectedPortHomeRequest,
    SelectedPortHomeResult,
};

#[test]
fn selected_linked_setup_retains_reply_until_backing_or_close() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    use std::os::fd::AsRawFd;

    for (udp, operation) in [
        (false, 0x03f1_a31b),
        (true, 0x03f1_a306),
        (true, 0x03f1_a303),
        (false, 0x03f1_a30d),
        (true, 0x03f1_a30d),
    ] {
        for close in [false, true] {
            let mut scheduler = Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            )
            .unwrap();
            scheduler.kernel.claim_resident_home().unwrap();
            let caller = scheduler.test_admit_resident(SpawnOpts::default());
            let _globals = scheduler.install_vm_globals();
            let protocol = if udp {
                dreamvm_bif_inet::InetDriverProtocol::Udp
            } else {
                dreamvm_bif_inet::InetDriverProtocol::Tcp
            };
            let identity = scheduler
                .io
                .port_table
                .prepare_selected_port_open(
                    dreamvm_port::ResidentPortOpen::InetDriver {
                        parallelism: false,
                        protocol,
                        binary_mode: true,
                        name: if udp { "udp_inet" } else { "tcp_inet" }.to_owned(),
                    },
                    caller.clone(),
                )
                .unwrap();
            let port = identity.port().clone();
            identity.prepare_host(runtime.handle()).unwrap().commit();
            // Keep the external donor alive through backing refusal and reply
            // retirement. FDOPEN must never acquire ownership of this descriptor.
            let tcp_donor = if !udp && operation == 0x03f1_a30d {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
                Some((client, listener.accept().unwrap().0))
            } else {
                None
            };
            let udp_donor = (udp && operation == 0x03f1_a30d)
                .then(|| std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
            if operation != 0x03f1_a30d {
                scheduler
                    .io
                    .port_table
                    .prepare_inet_driver_control(
                        &port,
                        0x03f1_a301,
                        &[1, if udp { 2 } else { 1 }, if udp { 2 } else { 1 }],
                    )
                    .unwrap()
                    .unwrap()
                    .commit();
                if !udp {
                    let bind = scheduler
                        .io
                        .port_table
                        .prepare_inet_bind_request(&port, &[1, 0, 0, 127, 0, 0, 1])
                        .unwrap()
                        .unwrap()
                        .unwrap();
                    assert!(matches!(
                        scheduler
                            .io
                            .port_table
                            .bind_inet_driver_after_admission(&port, &bind)
                            .unwrap(),
                        Some(dreamvm_bif_inet::InetDriverBindEffectResult::Finished(Ok(
                            _
                        )))
                    ));
                }
            }
            let data = match operation {
                0x03f1_a30d => {
                    let fd = if let Some((client, _)) = &tcp_donor {
                        client.as_raw_fd()
                    } else {
                        udp_donor.as_ref().unwrap().as_raw_fd()
                    };
                    let mut bytes = vec![1, if udp { 2 } else { 1 }];
                    bytes.extend_from_slice(&fd.to_be_bytes());
                    bytes.extend_from_slice(&1_u32.to_be_bytes());
                    bytes
                }
                0x03f1_a303 => vec![255, 255, 255, 255, 1, 0, 9, 127, 0, 0, 1],
                0x03f1_a306 => vec![1, 0, 0, 127, 0, 0, 1],
                _ => vec![0, 5],
            };
            let effects = dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                scheduler.kernel.host_op_sender(),
                caller.clone(),
            )
            .unwrap();
            scheduler
                .io
                .port_table
                .fail_next_linked_backing_preparation_for_test();
            let mut input = None;
            scheduler.apply_original_home_port_request_after_input(
                SelectedPortHomeRequest {
                    command_execution: SelectedPortCommandExecution::Queued,
                    port: port.clone(),
                    resume_ip: 17,
                    call: SelectedPortHomeCall::Control { operation, data },
                    completion: effects.into(),
                },
                &mut input,
            );
            assert!(input.is_none());
            assert!(
                !scheduler
                    .io
                    .port_table
                    .linked_setup_is_ready(&port, operation, &[])
                    .unwrap()
            );
            assert!(
                scheduler.kernel.take_one_trusted_host_op().is_none(),
                "no reply before backing"
            );
            let Some(HostOp::SelectedPortHome(request)) =
                scheduler.kernel.take_pending_host_relationship()
            else {
                panic!("original Home owns the successful host result");
            };
            let SelectedPortHomeCall::ControlAwaitBacking { result, .. } = &request.call else {
                panic!("host effect is not retained as original bytes");
            };
            assert_eq!(result[0], 1);
            let original_reply = result.clone();
            // Retrying the original head cannot replay the setup syscall, even if
            // its backing remains refused. Its stored reply is unchanged.
            scheduler.apply_original_home_port_request_after_input(*request, &mut input);
            assert!(scheduler.kernel.take_one_trusted_host_op().is_none());
            if close {
                let reason = OwnedTerm::portable_atom(Atom::known("normal"));
                let mut closed = scheduler.io.port_table.close_port(&port).unwrap().unwrap();
                closed.finish_close_callbacks(&reason, &reason);
                closed.into_parts().2.retire().unwrap();
            } else {
                scheduler.io.port_table.advance_linked_tcp_connect();
            }
            assert!(
                scheduler
                    .io
                    .port_table
                    .linked_setup_is_ready(&port, operation, &[])
                    .unwrap()
            );
            let Some(HostOp::SelectedPortHome(request)) =
                scheduler.kernel.take_pending_host_relationship()
            else {
                panic!("the same Home head survives refusal");
            };
            scheduler.apply_original_home_port_request_after_input(*request, &mut input);
            let Some(HostOp::Resident { subject, op, .. }) =
                scheduler.kernel.take_one_trusted_host_op()
            else {
                panic!("one original completion");
            };
            let ResidentHostOp::PortHomeCompleted(completed) = *op else {
                panic!("one original completion");
            };
            assert_eq!(subject, caller);
            assert_eq!(completed.port, port);
            assert_eq!(completed.resume_ip, 17);
            assert!(completed.incident.is_none());
            let SelectedPortHomeResult::Control {
                result: Ok(reply),
                binary_reply: false,
            } = completed.result
            else {
                panic!("retain the original successful setup result");
            };
            assert_eq!(reply, original_reply);
            assert!(scheduler.kernel.take_one_trusted_host_op().is_none());
            assert!(scheduler.kernel.take_pending_host_relationship().is_none());
            if let Some((client, _)) = &tcp_donor {
                assert!(client.peer_addr().is_ok(), "the donor remains open");
            }
            if let Some(donor) = &udp_donor {
                assert!(donor.local_addr().is_ok(), "the donor remains open");
            }
        }
    }
}
