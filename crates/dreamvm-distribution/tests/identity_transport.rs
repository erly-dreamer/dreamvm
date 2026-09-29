//! Selected identity payloads through both distribution wire modes.
//!
//! OTP `external.c` keeps pid, port, and reference node and creation numbers
//! in the ETF body. A warmed distribution atom cache changes the envelope,
//! not those identity fields. The selected router then retains one compiled
//! destination recipe without materializing a raw DREAM term.

#![cfg(feature = "term-heap-kernel-migration")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::collect_dist_events;
use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox, OwnedMessagePayload};
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use erly_erldist::{Connection, DFlag, DFlags, DistEvent, DistMessage};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid, Port, Ref};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

#[test]
fn selected_identity_recipe_survives_pass_through_and_warm_atom_cache() {
    let domain = VmIdentityDomain::new();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("fresh identity domain");
    let local_node = NodeName::parse("receiver@identity-transport.test").unwrap();
    let mut reservation =
        NodeIdentityReservation::exact(local_node.clone(), 41).expect("unique local incarnation");
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate local identity");
    let target = domain.mint_pid(7, 0).expect("local target").to_erly();
    let current_pid = Pid::new(atom(local_node.as_str()), 101, 0, 41);
    let stale_pid = Pid::new(atom(local_node.as_str()), 102, 0, 40);
    let foreign_pid = Pid::new(atom("foreign@identity-transport.test"), 103, 0, 17);
    let current_port = Port::new(atom(local_node.as_str()), 201, 41);
    let stale_port = Port::new(atom(local_node.as_str()), 202, 40);
    let foreign_ref = Ref::new(atom("foreign@identity-transport.test"), 17, &[301, 0, 0])
        .expect("foreign reference");
    let payload = EtfTerm::Tuple(vec![
        EtfTerm::Pid(current_pid.clone()),
        EtfTerm::Pid(stale_pid.clone()),
        EtfTerm::Pid(foreign_pid.clone()),
        EtfTerm::Port(current_port.clone()),
        EtfTerm::Port(stale_port.clone()),
        EtfTerm::Reference(foreign_ref.clone()),
    ]);
    let atoms = Arc::new(AtomTable::default());
    let peer = NodeName::parse("peer@identity-transport.test").unwrap();

    for cached in [false, true] {
        let flags = if cached {
            DFlags::default()
        } else {
            DFlags::default().clear(DFlag::DistHdrAtomCache)
        };
        let mut wire_sender = Connection::establish(flags, 1, 1);
        let mut wire_receiver = Connection::establish(flags, 1, 1);
        let (inbox, receiver) = DistInbox::new_in_domain(domain.clone());
        for round in 0..2 {
            let frame = wire_sender
                .send(DistMessage::Send {
                    to: target.clone(),
                    message: payload.clone(),
                    trace_token: None,
                })
                .expect("encode one distribution frame");
            if cached {
                assert_eq!(&frame[4..6], &[131, b'D']);
                if round == 1 {
                    assert!(wire_sender.atom_cache_stats().unwrap().outbound_hits > 0);
                }
            } else {
                assert_eq!(frame[4], b'p');
                assert!(wire_sender.atom_cache_stats().is_none());
            }
            let events = wire_receiver.feed_bytes(&frame);
            let [DistEvent::Message(message)] = events.as_slice() else {
                panic!("one decoded distribution message expected");
            };
            let DistMessage::Send {
                message: decoded, ..
            } = message.as_ref()
            else {
                panic!("expected DOP_SEND");
            };
            let EtfTerm::Tuple(fields) = decoded else {
                panic!("identity payload must remain a tuple");
            };
            assert!(matches!(&fields[0], EtfTerm::Pid(pid) if pid == &current_pid));
            assert!(matches!(&fields[1], EtfTerm::Pid(pid) if pid == &stale_pid));
            assert!(matches!(&fields[2], EtfTerm::Pid(pid) if pid == &foreign_pid));
            assert!(matches!(&fields[3], EtfTerm::Port(port) if port == &current_port));
            assert!(matches!(&fields[4], EtfTerm::Port(port) if port == &stale_port));
            assert!(
                matches!(&fields[5], EtfTerm::Reference(reference) if reference == &foreign_ref)
            );

            assert!(
                collect_dist_events(message, &atoms, &inbox, &peer)
                    .expect("selected router accepts the decoded payload")
            );
            let Some(DreamDistEvent::Send { to, message }) = receiver.take_front() else {
                panic!("selected inbox must retain one send");
            };
            assert_eq!(to.to_erly(), target);
            let (payload, _, _, _) = message.into_parts();
            let OwnedMessagePayload::Etf(recipe) = payload else {
                panic!("inbound payload must stay a destination recipe");
            };
            let plan = recipe.prepare_plan().expect("bounded destination plan");
            drop(plan);
            assert!(receiver.take_front().is_none());
        }
    }
}
