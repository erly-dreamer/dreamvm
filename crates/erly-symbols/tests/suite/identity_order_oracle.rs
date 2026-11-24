// Differential oracle for erly-symbols PID and port ordering.

use std::cmp::Ordering;
use std::collections::HashMap;

use erly_symbols::{Atom, Pid, Port};

#[derive(Debug)]
struct Entry {
    description: String,
    kind: String,
    left: String,
    right: String,
    ordering: String,
}

fn parse_oracle(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut fields: Option<HashMap<String, String>> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            if let Some(fields) = fields.take() {
                entries.push(entry(fields));
            }
            fields = Some(HashMap::new());
            continue;
        }
        if let (Some(fields), Some((key, value))) = (fields.as_mut(), line.split_once('=')) {
            let value = value.trim();
            if let Some(value) = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
            {
                fields.insert(key.trim().to_string(), value.to_string());
            }
        }
    }
    if let Some(fields) = fields {
        entries.push(entry(fields));
    }
    entries
}

fn entry(fields: HashMap<String, String>) -> Entry {
    let get = |key: &str| {
        fields
            .get(key)
            .unwrap_or_else(|| panic!("oracle entry missing {key}"))
            .clone()
    };
    Entry {
        description: get("description"),
        kind: get("kind"),
        left: get("left"),
        right: get("right"),
        ordering: get("ordering"),
    }
}

fn expected_ordering(value: &str) -> Ordering {
    match value {
        "lt" => Ordering::Less,
        "eq" => Ordering::Equal,
        "gt" => Ordering::Greater,
        other => panic!("unknown oracle ordering {other:?}"),
    }
}

fn parse_pid(fields: &str) -> Pid {
    let mut fields = fields.split(',');
    let node = Atom::known(fields.next().expect("pid node"));
    let id = fields.next().expect("pid id").parse().expect("u32 pid id");
    let serial = fields
        .next()
        .expect("pid serial")
        .parse()
        .expect("u32 pid serial");
    let creation = fields
        .next()
        .expect("pid creation")
        .parse()
        .expect("u32 pid creation");
    assert!(fields.next().is_none(), "unexpected pid oracle field");
    Pid::new(node, id, serial, creation)
}

fn parse_port(fields: &str) -> Port {
    let mut fields = fields.split(',');
    let node = Atom::known(fields.next().expect("port node"));
    let id = fields
        .next()
        .expect("port id")
        .parse()
        .expect("u64 port id");
    let creation = fields
        .next()
        .expect("port creation")
        .parse()
        .expect("u32 port creation");
    assert!(fields.next().is_none(), "unexpected port oracle field");
    Port::new(node, id, creation)
}

#[test]
fn identity_order_matches_otp() {
    let entries = parse_oracle(include_str!("../fixtures/identity_order_oracle.toml"));
    assert!(!entries.is_empty(), "identity-order oracle is empty");
    for entry in entries {
        let expected = expected_ordering(&entry.ordering);
        let actual = match entry.kind.as_str() {
            "pid" => parse_pid(&entry.left).cmp(&parse_pid(&entry.right)),
            "port" => parse_port(&entry.left).cmp(&parse_port(&entry.right)),
            other => panic!("unknown identity kind {other:?}"),
        };
        assert_eq!(actual, expected, "{}", entry.description);
    }
}
