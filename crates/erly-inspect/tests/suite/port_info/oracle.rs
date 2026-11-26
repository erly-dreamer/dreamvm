use std::collections::BTreeSet;

use erly_etf::{Term, decode_with_prefix};
use erly_inspect::port_info::{
    Item, Locking, PortInfoItem, parse_port_info_item_reply, parse_port_info_reply,
    parse_ports_reply,
};
use erly_symbols::{Atom, Port};

const ORACLE_TOML: &str = include_str!("../../fixtures/port_info_oracle.toml");

const EXPECTED_ROSTER: [(&str, &str); 19] = [
    ("ports_all", "-"),
    ("info1", "-"),
    ("info2", "id"),
    ("info2", "connected"),
    ("info2", "links"),
    ("info2", "name"),
    ("info2", "input"),
    ("info2", "output"),
    ("info2", "os_pid"),
    ("info2", "memory"),
    ("info2", "queue_size"),
    ("info2", "monitors"),
    ("info2", "monitored_by"),
    ("info2", "parallelism"),
    ("info2", "locking"),
    ("info2_regname_absent", "-"),
    ("info2_regname_present", "-"),
    ("dead_info1", "-"),
    ("dead_info2", "-"),
];

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    scenario: String,
    extra: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    let mut seen = BTreeSet::new();
    for entry in &parsed.entry {
        assert!(
            seen.insert((entry.scenario.as_str(), entry.extra.as_str())),
            "duplicate oracle scenario ({}, {})",
            entry.scenario,
            entry.extra
        );
    }
    let expected: BTreeSet<(&str, &str)> = EXPECTED_ROSTER.into_iter().collect();
    assert_eq!(seen, expected, "port_info oracle roster mismatch");
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

/// Map a `port_info/2` item name string to its `Item` variant.
fn item_from_str(s: &str) -> Item {
    match s {
        "connected" => Item::Connected,
        "id" => Item::Id,
        "input" => Item::Input,
        "links" => Item::Links,
        "locking" => Item::Locking,
        "memory" => Item::Memory,
        "monitors" => Item::Monitors,
        "monitored_by" => Item::MonitoredBy,
        "name" => Item::Name,
        "os_pid" => Item::OsPid,
        "output" => Item::Output,
        "parallelism" => Item::Parallelism,
        "queue_size" => Item::QueueSize,
        "registered_name" => Item::RegisteredName,
        other => panic!("unknown item name in oracle extra: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn port_info_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.scenario.as_str() {
            "ports_all" => assert_ports_all(entry, reply),
            "info1" => assert_info1(entry, reply),
            "info2" => assert_info2(entry, reply),
            "info2_regname_absent" => assert_regname_absent(entry, reply),
            "info2_regname_present" => assert_regname_present(entry, reply),
            "dead_info1" => assert_dead_info1(entry, reply),
            "dead_info2" => assert_dead_info2(entry, reply),
            other => panic!("unknown scenario in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-scenario assertion helpers
// ---------------------------------------------------------------------------

/// `erlang:ports/0` -- decoder returns the exact captured ordered port list.
fn assert_ports_all(entry: &Entry, reply: Term) {
    let ports = parse_ports_reply(reply, "erlang:ports/0")
        .unwrap_or_else(|e| panic!("{}: parse_ports_reply failed: {e:?}", entry.description));
    let node = Atom::known("nonode@nohost");
    assert_eq!(
        ports,
        vec![Port::new(node.clone(), 0, 0), Port::new(node, 3, 0)],
        "{}: ports/0 must decode both captured ports in order",
        entry.description
    );
}

/// `erlang:port_info(Port)` -- full proplist for the live spawned port.
///
/// OTP's `port_info/1` for a spawned port always carries name, id,
/// connected, links, input, output, and os_pid (spawned -> Some).
fn assert_info1(entry: &Entry, reply: Term) {
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap_or_else(|e| panic!("{}: parse_port_info_reply failed: {e:?}", entry.description))
        .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    assert!(
        info.id.is_some(),
        "{}: id present in /1 proplist",
        entry.description
    );
    assert!(
        info.connected.is_some(),
        "{}: connected present in /1 proplist",
        entry.description
    );
    let links = info
        .links
        .as_deref()
        .expect("links key present in /1 proplist");
    assert_eq!(
        links.len(),
        1,
        "{}: spawned port links to its connected pid",
        entry.description
    );
    assert_eq!(
        Some(&links[0]),
        info.connected.as_ref(),
        "{}: linked pid matches connected pid",
        entry.description
    );
    assert_eq!(
        info.name.as_deref(),
        Some("cat"),
        "{}: name is the spawned command",
        entry.description
    );
    assert!(
        info.input.is_some(),
        "{}: input present in /1 proplist",
        entry.description
    );
    assert!(
        info.output.is_some(),
        "{}: output present in /1 proplist",
        entry.description
    );
    // The port has no registered name in the /1 scenario (it is only
    // registered later, for the dedicated /2 present-name scenario), so
    // OTP omits the registered_name key from the /1 proplist entirely.
    assert!(
        info.registered_name.is_none(),
        "{}: registered_name omitted from /1 for anonymous port",
        entry.description
    );
    // Spawned `cat` port carries a real os_pid.
    assert!(
        matches!(info.os_pid, Some(Some(_))),
        "{}: spawned port carries an os_pid",
        entry.description
    );
}

/// `erlang:port_info(Port, Item)` -- assert the decoded variant matches
/// the requested item and carries a well-typed value.
fn assert_info2(entry: &Entry, reply: Term) {
    let item = item_from_str(&entry.extra);
    let decoded = parse_port_info_item_reply(reply, &item, "erlang:port_info/2")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_port_info_item_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: expected Some(item), got None", entry.description));

    match (&item, &decoded) {
        (Item::Id, PortInfoItem::Id(_)) => {}
        (Item::Connected, PortInfoItem::Connected(_)) => {}
        (Item::Links, PortInfoItem::Links(_)) => {}
        (Item::Name, PortInfoItem::Name(name)) => assert_eq!(
            name, "cat",
            "{}: name is the spawned command",
            entry.description
        ),
        (Item::Input, PortInfoItem::Input(_)) => {}
        (Item::Output, PortInfoItem::Output(_)) => {}
        (Item::OsPid, PortInfoItem::OsPid(os_pid)) => assert!(
            os_pid.is_some(),
            "{}: spawned port carries an os_pid",
            entry.description
        ),
        (Item::Memory, PortInfoItem::Memory(_)) => {}
        (Item::QueueSize, PortInfoItem::QueueSize(_)) => {}
        (Item::Monitors, PortInfoItem::Monitors(_)) => {}
        (Item::MonitoredBy, PortInfoItem::MonitoredBy(_)) => {}
        (Item::Parallelism, PortInfoItem::Parallelism(_)) => {}
        (Item::Locking, PortInfoItem::Locking(lock)) => assert!(
            // The `cat` pipe port reports a real locking mode.
            matches!(
                lock,
                Locking::PortLevel | Locking::DriverLevel | Locking::None
            ),
            "{}: locking is a documented variant",
            entry.description
        ),
        (item, decoded) => panic!(
            "{}: item {item:?} decoded to mismatched variant {decoded:?}",
            entry.description
        ),
    }
}

/// `erlang:port_info(Port, registered_name)` for an anonymous port --
/// OTP returns the bare `[]`, decoding to `RegisteredName(None)`.
fn assert_regname_absent(entry: &Entry, reply: Term) {
    let decoded = parse_port_info_item_reply(reply, &Item::RegisteredName, "erlang:port_info/2")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_port_info_item_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: expected Some(item), got None", entry.description));
    assert_eq!(
        decoded,
        PortInfoItem::RegisteredName(None),
        "{}: anonymous port -> RegisteredName(None) (OTP returns [])",
        entry.description
    );
}

/// `erlang:port_info(Port, registered_name)` for a registered port --
/// OTP returns `{registered_name, Atom}`, decoding to
/// `RegisteredName(Some(atom))`.
fn assert_regname_present(entry: &Entry, reply: Term) {
    let decoded = parse_port_info_item_reply(reply, &Item::RegisteredName, "erlang:port_info/2")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_port_info_item_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: expected Some(item), got None", entry.description));
    match decoded {
        PortInfoItem::RegisteredName(Some(atom)) => assert_eq!(
            atom.as_str(),
            "oracle_port",
            "{}: registered name is oracle_port",
            entry.description
        ),
        other => panic!(
            "{}: expected RegisteredName(Some(_)), got {other:?}",
            entry.description
        ),
    }
}

/// `erlang:port_info(DeadPort)` -- dead port decodes to None.
fn assert_dead_info1(entry: &Entry, reply: Term) {
    let result = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap_or_else(|e| panic!("{}: parse_port_info_reply failed: {e:?}", entry.description));
    assert!(
        result.is_none(),
        "{}: dead port -> None (OTP returns undefined), got {result:?}",
        entry.description
    );
}

/// `erlang:port_info(DeadPort, id)` -- dead port decodes to None.
fn assert_dead_info2(entry: &Entry, reply: Term) {
    let result =
        parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap_or_else(|e| {
            panic!(
                "{}: parse_port_info_item_reply failed: {e:?}",
                entry.description
            )
        });
    assert!(
        result.is_none(),
        "{}: dead port -> None (OTP returns undefined), got {result:?}",
        entry.description
    );
}
