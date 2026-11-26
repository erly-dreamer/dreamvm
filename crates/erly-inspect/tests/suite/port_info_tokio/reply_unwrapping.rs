use dreamvm_test_support::otp_harness::mock::{atom, atom_term, mock_rpc, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_etf::Term;
use erly_inspect::port_info::tokio::{
    Item, Locking, PortInfoError, PortInfoItem, PortInfoTokioClient, PortInfoTokioClientError,
};
use erly_symbols::{Pid, Port};

fn port() -> Port {
    Port::new(atom("peer@localhost"), 7, 1)
}

fn pid() -> Pid {
    Pid::new(atom("peer@localhost"), 3, 0, 1)
}

fn tuple(key: &str, value: Term) -> Term {
    Term::Tuple(vec![atom_term(key), value])
}

fn charlist(value: &str) -> Term {
    proper_list(value.bytes().map(Term::SmallInteger).collect::<Vec<_>>())
}

fn client(replies: Vec<Term>) -> PortInfoTokioClient<MockAsyncAdapter> {
    let (adapter, _) = MockAsyncAdapter::new(replies);
    PortInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

#[tokio::test]
async fn ports_and_info_decode_typed_results() {
    let port = port();
    let pid = pid();
    let info = proper_list(vec![
        tuple("id", Term::Integer(7)),
        tuple("connected", Term::Pid(pid.clone())),
        tuple("links", proper_list(vec![Term::Pid(pid.clone())])),
        tuple("name", charlist("tcp_inet")),
        tuple("input", Term::Integer(12)),
        tuple("output", Term::Integer(34)),
        tuple("registered_name", atom_term("listener")),
        tuple("os_pid", Term::Integer(456)),
    ]);
    let live = client(vec![proper_list(vec![Term::Port(port.clone())]), info]);

    assert_eq!(live.ports().await.unwrap(), std::slice::from_ref(&port));
    let decoded = live.info(port).await.unwrap();
    assert_eq!(decoded.id, Some(7));
    assert_eq!(decoded.connected, Some(pid.clone()));
    assert_eq!(decoded.links.as_deref(), Some(std::slice::from_ref(&pid)));
    assert_eq!(decoded.name.as_deref(), Some("tcp_inet"));
    assert_eq!(decoded.input, Some(12));
    assert_eq!(decoded.output, Some(34));
    assert_eq!(
        decoded.registered_name.as_ref().map(|name| name.as_str()),
        Some("listener")
    );
    assert_eq!(decoded.os_pid, Some(Some(456)));
}

#[tokio::test]
async fn every_info_item_option_decodes_through_client() {
    let port = port();
    let pid = pid();
    let replies = vec![
        tuple("connected", Term::Pid(pid.clone())),
        tuple("id", Term::Integer(7)),
        tuple("input", Term::Integer(8)),
        tuple("links", proper_list(vec![Term::Pid(pid.clone())])),
        tuple("locking", atom_term("false")),
        tuple("memory", Term::Integer(9)),
        tuple(
            "monitors",
            proper_list(vec![tuple("process", Term::Pid(pid.clone()))]),
        ),
        tuple("monitored_by", proper_list(vec![Term::Pid(pid.clone())])),
        tuple("name", charlist("tcp_inet")),
        tuple("os_pid", atom_term("undefined")),
        tuple("output", Term::Integer(10)),
        tuple("parallelism", atom_term("true")),
        tuple("queue_size", Term::Integer(11)),
        Term::Nil,
    ];
    let live = client(replies);

    assert_eq!(
        live.info_item(port.clone(), Item::Connected).await.unwrap(),
        Some(PortInfoItem::Connected(pid.clone()))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Id).await.unwrap(),
        Some(PortInfoItem::Id(7))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Input).await.unwrap(),
        Some(PortInfoItem::Input(8))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Links).await.unwrap(),
        Some(PortInfoItem::Links(vec![pid.clone()]))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Locking).await.unwrap(),
        Some(PortInfoItem::Locking(Locking::None))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Memory).await.unwrap(),
        Some(PortInfoItem::Memory(9))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Monitors).await.unwrap(),
        Some(PortInfoItem::Monitors(vec![pid.clone()]))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::MonitoredBy)
            .await
            .unwrap(),
        Some(PortInfoItem::MonitoredBy(vec![pid]))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Name).await.unwrap(),
        Some(PortInfoItem::Name("tcp_inet".to_owned()))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::OsPid).await.unwrap(),
        Some(PortInfoItem::OsPid(None))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Output).await.unwrap(),
        Some(PortInfoItem::Output(10))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::Parallelism)
            .await
            .unwrap(),
        Some(PortInfoItem::Parallelism(true))
    );
    assert_eq!(
        live.info_item(port.clone(), Item::QueueSize).await.unwrap(),
        Some(PortInfoItem::QueueSize(11))
    );
    assert_eq!(
        live.info_item(port, Item::RegisteredName).await.unwrap(),
        Some(PortInfoItem::RegisteredName(None))
    );
}

#[tokio::test]
async fn dead_port_signals_preserve_method_semantics() {
    let port = port();
    let live = client(vec![atom_term("undefined"), atom_term("undefined")]);

    let error = live.info(port.clone()).await.unwrap_err();
    assert!(matches!(
        error,
        PortInfoTokioClientError::PortDead { port: dead } if dead == port
    ));
    assert!(live.info_item(port, Item::Id).await.unwrap().is_none());
}

#[tokio::test]
async fn bad_rpc_and_malformed_replies_are_typed() {
    let live = client(vec![
        Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]),
        atom_term("garbage"),
    ]);

    assert!(matches!(
        live.ports().await.unwrap_err(),
        PortInfoTokioClientError::BadRpc {
            call: "erlang:ports",
            ..
        }
    ));
    assert!(matches!(
        live.info(port()).await.unwrap_err(),
        PortInfoTokioClientError::Codec(PortInfoError::UnexpectedReply {
            call: "erlang:port_info/1",
            ..
        })
    ));
}

#[tokio::test]
async fn adapter_failure_surfaces_node_down() {
    let (adapter, _) = MockAsyncAdapter::failing();
    let live = PortInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(matches!(
        live.ports().await.unwrap_err(),
        PortInfoTokioClientError::NodeDown { .. }
    ));
}

#[tokio::test]
async fn set_rpc_timeout_enforces_configured_deadline() {
    let budget = std::time::Duration::from_millis(25);
    let mut live = client(vec![]);
    live.set_rpc_timeout(budget);
    assert_eq!(live.rpc_timeout(), budget);

    let start = std::time::Instant::now();
    let err = tokio::time::timeout(std::time::Duration::from_secs(4), live.ports())
        .await
        .expect("configured 25ms timeout must fire well before 4s guard (default is 5s)")
        .unwrap_err();
    let elapsed = start.elapsed();

    assert!(matches!(
        err,
        PortInfoTokioClientError::RpcTimeout {
            call: "erlang:ports"
        }
    ));
    assert!(
        elapsed >= std::time::Duration::from_millis(20),
        "expected configured 25ms deadline to govern expiry (got {elapsed:?})"
    );
}
