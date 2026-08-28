//! Differential oracle test for `dreamvm-port`.
//!
//! Loads the committed oracle TOML from `tests/oracles/port_oracle.toml`,
//! iterates each entry, and asserts DREAM's port message shapes match the
//! OTP-verified expected values.
//!
//! # Scope
//!
//! The v0.3 oracle verifies *message shapes* only (outer/inner tuple arity,
//! atom tag values).  Byte-exact I/O content and exit-status propagation
//! defer to v0.4 when a hermetic child-process fixture runner is available.
//! See the oracle TOML header for the full deferral rationale.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_port::ops::{port_closed_message, port_data_message, port_info_1, port_info_2};
use dreamvm_port::{PortConfig, PortTable};
use dreamvm_term::{Port as DreamPort, ReprOwned, ReprView, Term, VmIdentityDomain};

// ---------------------------------------------------------------------------
// Oracle file schema
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct PortOracleEntry {
    name: String,
    oracle_tag: String,
    #[allow(dead_code)]
    description: String,
    expected_value: String,
}

#[derive(Debug, serde::Deserialize)]
struct PortOracleFile {
    provenance: OracleProvenance,
    entries: Vec<PortOracleEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct OracleProvenance {
    otp_version: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_port(table: &PortTable, n: u64) -> DreamPort {
    table
        .identity_domain()
        .mint_port(n)
        .expect("valid test port")
}

fn local_handle() -> tokio::runtime::Handle {
    use std::sync::OnceLock;
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
    rt.handle().clone()
}

fn make_cat_table() -> (PortTable, DreamPort, tokio::runtime::Handle) {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner_pid = table
        .identity_domain()
        .mint_pid(1, 0)
        .expect("valid test pid");
    let cfg = PortConfig {
        program: "/bin/cat".to_string(),
        binary_mode: true,
        ..Default::default()
    };
    let port_id = table
        .open_port(&cfg, owner_pid, &handle)
        .expect("spawn /bin/cat");
    (table, port_id, handle)
}

/// Dispatch an oracle tag to a measurable property string.
fn dispatch_tag(tag: &str) -> String {
    let shape_table = PortTable::new(VmIdentityDomain::new());
    let port = make_port(&shape_table, 1);

    match tag {
        // --- data message shape ---
        "data_msg_outer_arity" => {
            let msg = port_data_message(&port, b"hi\n".to_vec(), true);
            match msg.view() {
                ReprView::Tuple(elems) => elems.len().to_string(),
                _ => panic!("data message must be a tuple"),
            }
        }
        "data_msg_inner_arity" => {
            let msg = port_data_message(&port, b"hi\n".to_vec(), true);
            let ReprView::Tuple(outer) = msg.view() else {
                panic!("must be tuple");
            };
            match outer[1].view() {
                ReprView::Tuple(inner) => inner.len().to_string(),
                _ => panic!("inner must be tuple"),
            }
        }
        "data_msg_inner_tag" => {
            let msg = port_data_message(&port, b"hi\n".to_vec(), true);
            let ReprView::Tuple(outer) = msg.view() else {
                panic!("must be tuple");
            };
            let ReprView::Tuple(inner) = outer[1].view() else {
                panic!("inner must be tuple");
            };
            match inner[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => panic!("inner tag must be atom"),
            }
        }

        // --- closed message shape ---
        "closed_msg_arity" => {
            let msg = port_closed_message(&port);
            match msg.view() {
                ReprView::Tuple(elems) => elems.len().to_string(),
                _ => panic!("closed message must be a tuple"),
            }
        }
        "closed_msg_tag" => {
            let msg = port_closed_message(&port);
            let ReprView::Tuple(elems) = msg.view() else {
                panic!("must be tuple");
            };
            match elems[1].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => panic!("closed tag must be atom"),
            }
        }

        // --- port_info connected key ---
        "port_info_connected_key_present" => {
            let (mut table, port_id, _handle) = make_cat_table();
            let port_term = Term::from(port_id);
            let list = port_info_1(port_term, &table).expect("port_info/1 must succeed");
            table.drain_port_messages(); // drain so drop is clean
            let mut cur = list;
            let mut found = false;
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        if let ReprView::Tuple(elems) = head.view()
                            && elems.len() == 2
                            && let ReprView::Atom(a) = elems[0].view()
                            && a.atom().as_str() == "connected"
                        {
                            found = true;
                        }
                        cur = tail;
                    }
                    _ => break,
                }
            }
            found.to_string()
        }
        "port_info_2_connected_is_pid" => {
            let (table, port_id, _handle) = make_cat_table();
            let port_term = Term::from(port_id);
            let connected_atom = Term::atom(erly_symbols::Atom::from_utf8(b"connected").unwrap());
            let result = port_info_2(port_term, connected_atom, &table)
                .expect("port_info/2 connected must succeed");
            // result is {connected, Pid}
            let ReprOwned::Tuple(elems) = result.into_repr_owned() else {
                return "false".to_string();
            };
            matches!(elems[1].view(), ReprView::Pid(_)).to_string()
        }

        // --- spawn mode ---
        "spawn_shell_delivers_data" => {
            let handle = local_handle();
            let mut table = PortTable::new(VmIdentityDomain::new());
            let owner_pid = table
                .identity_domain()
                .mint_pid(1, 0)
                .expect("valid test pid");
            let cfg = PortConfig {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "echo oracle_spawn_test".to_string()],
                binary_mode: true,
                ..Default::default()
            };
            let _port_id = table
                .open_port(&cfg, owner_pid, &handle)
                .expect("spawn sh -c echo");
            handle.block_on(async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await
            });
            let msgs = table.drain_port_messages();
            let has_data = msgs.iter().any(|(_, _, m)| {
                if let dreamvm_port::PortMessage::Data(b) = m {
                    b.starts_with(b"oracle_spawn_test")
                } else {
                    false
                }
            });
            has_data.to_string()
        }

        other => panic!("unknown oracle_tag: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn port_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/port_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: PortOracleFile =
        toml::from_str(&toml_text).unwrap_or_else(|e| panic!("failed to parse oracle: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "provenance otp_version mismatch"
    );

    let mut dispatched = 0usize;
    for entry in &oracle.entries {
        let got = dispatch_tag(&entry.oracle_tag);
        assert_eq!(
            got, entry.expected_value,
            "oracle entry {:?} (tag {:?}): expected {:?}, got {:?}",
            entry.name, entry.oracle_tag, entry.expected_value, got
        );
        dispatched += 1;
    }

    eprintln!(
        "port_oracle_passes: {dispatched} entries dispatched against OTP {}",
        oracle.provenance.otp_version
    );
}

#[test]
fn port_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/port_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: PortOracleFile = toml::from_str(&toml_text).expect("oracle parses cleanly");
    assert!(
        !oracle.entries.is_empty(),
        "oracle must have at least one entry"
    );
}

// ---------------------------------------------------------------------------
// Integration test: spawn /bin/cat, send a line, receive it back
// ---------------------------------------------------------------------------

#[test]
fn integration_cat_echo() {
    use dreamvm_port::ops::port_command;
    use dreamvm_port::{PortMessage, PortTable};

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| {
            tokio::runtime::Runtime::new().expect("integration test tokio runtime")
        });
        rt.handle().clone()
    }

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());

    // open_port({spawn_executable, "/bin/cat"}, [])
    let cat_config = dreamvm_port::PortConfig {
        program: "/bin/cat".to_string(),
        binary_mode: true,
        ..Default::default()
    };
    let owner_pid = table
        .identity_domain()
        .mint_pid(42, 0)
        .expect("valid test pid");
    let port_id = table
        .open_port(&cat_config, owner_pid, &handle)
        .expect("spawn /bin/cat must succeed");

    // port_command(Port, <<"line\n">>).  Enter the runtime context so
    // `trap_io` inside `Port::write` can find the handle and fall back to
    // the synchronous `block_on` path (off-slot test mode).
    let port_term = Term::from(port_id.clone());
    let data = Term::binary(b"line\n".to_vec());
    let result = {
        let _guard = handle.enter();
        port_command(port_term, data, &mut table)
    };
    assert!(result.is_ok(), "port_command must succeed");

    // Wait for the reader task to forward the echoed output.
    handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

    let msgs = table.drain_port_messages();
    let data_bytes: Vec<Vec<u8>> = msgs
        .into_iter()
        .filter(|(id, _, _)| *id == port_id)
        .filter_map(|(_, _, msg)| {
            if let PortMessage::Data(b) = msg {
                Some(b)
            } else {
                None
            }
        })
        .collect();

    assert!(!data_bytes.is_empty(), "/bin/cat must echo stdin to stdout");
    let combined: Vec<u8> = data_bytes.into_iter().flatten().collect();
    assert_eq!(combined, b"line\n", "/bin/cat must echo 'line\\n' back");

    // port_close
    let _ = table.close_port(&port_id, &handle);
}
