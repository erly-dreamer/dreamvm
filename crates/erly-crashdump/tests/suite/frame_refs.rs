//! Stack frame and monitor reference tests.

use erly_crashdump::{StackFrame, from_bytes};

const FIXTURE: &[u8] = include_bytes!("../fixtures/frame-refs.dump");

#[test]
fn registers_follow_their_frame() {
    let dump = from_bytes(FIXTURE).unwrap();
    let registers = dump.stack_registers("<0.186.0>").unwrap();
    let pairs = |regs: Vec<erly_crashdump::StackRegister>| {
        regs.into_iter()
            .map(|r| (r.name, r.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(registers.top),
        [
            ("y0", "N"),
            ("y1", "I80"),
            ("y2", "N"),
            ("y3", "H7F19A7EA4EE0"),
            ("y4", "P<0.120.0>")
        ]
        .map(|(n, v)| (n.to_owned(), v.to_owned()))
    );
    assert_eq!(
        pairs(registers.frames[0].clone()),
        [
            ("y0", "I80"),
            ("y1", "H7F19A7EA4EC8"),
            ("y2", "P<0.120.0>"),
            ("y3", "SCatch 0xC457B00 (gen_server:call/3 + 144)")
        ]
        .map(|(n, v)| (n.to_owned(), v.to_owned()))
    );
    let expected = [
        (
            "0x00007f19a7ea5c98",
            "SReturn addr 0xC457B00",
            Some("gen_server:call/3 + 144"),
        ),
        (
            "0x00007f19a7ea5cc0",
            "SReturn addr 0xC6F5978",
            Some("shop_session:handle_info/2 + 448"),
        ),
        (
            "0x00007f19a7ea5ce0",
            "SReturn addr 0xC45C96C",
            Some("gen_server:try_handle_info/3 + 172"),
        ),
        (
            "0x00007f19a7ea5d18",
            "SReturn addr 0xC45D908",
            Some("gen_server:handle_msg/3 + 1240"),
        ),
        (
            "0x00007f19a7ea5d38",
            "SReturn addr 0xC41EA84",
            Some("proc_lib:init_p_do_apply/3 + 188"),
        ),
        ("0x00007f19a7ea5d50", "SReturn addr 0xC202248", None),
    ];
    assert_eq!(registers.frames.len(), expected.len());
    assert!(registers.frames.last().unwrap().is_empty());
    for (actual, (address, info, mfa)) in dump.stacks[0].frames.iter().zip(expected) {
        let expected = StackFrame {
            address: address.into(),
            return_info: Some(info.into()),
            mfa: mfa.map(str::to_owned),
        };
        assert_eq!(actual.address, expected.address);
        assert_eq!(actual.return_info, expected.return_info);
        assert_eq!(actual.mfa, expected.mfa);
    }
    assert_eq!(dump.stacks[0].frames.len(), expected.len());
    assert!(dump.stack_registers("<0.999.0>").is_none());
}

#[test]
fn registers_without_frames_and_truncated_body() {
    let bytes = b"=erl_crash_dump:0.5\nSun Nov 15 12:17:29 2026\nSlogan: test\nSystem version: Erlang/OTP 29\nAtoms: 0\nCalling Thread: scheduler:1\n=proc_stack:<0.1.0>\ny0:N\nignored\ny12:A3:foo";
    let dump = from_bytes(bytes).unwrap();
    assert!(dump.is_truncated());
    let registers = dump.stack_registers("<0.1.0>").unwrap();
    assert_eq!(registers.top.len(), 2);
    assert_eq!(registers.top[1].value, "A3:foo");
    assert!(registers.frames.is_empty());
}

#[test]
fn reference_keys_match_external_word_order() {
    use erly_crashdump::{Atom, RefKey};
    use erly_symbols::Ref;
    let node = Atom::known("slow_ledger@127.0.0.1");
    let text = "#Ref<0.0.23811.1208664848.1816723457.166320>";
    let ids = [166320, 1816723457, 1208664848, 23811, 0];
    let key = RefKey::from_text(text, &node).unwrap();
    assert_eq!(key.ids, ids);
    assert_eq!(key.node, node);
    for creation in [1794734912, 0, 42] {
        assert_eq!(
            key,
            RefKey::from_ref(&Ref::new(node.clone(), creation, &ids).unwrap())
        );
    }
    let older = Ref::new(node.clone(), 7, &[123, 456, 789]).unwrap();
    assert_eq!(
        RefKey::from_text("#Ref<0.789.456.123>", &node),
        Some(RefKey::from_ref(&older))
    );
    assert_ne!(
        key,
        RefKey::from_ref(&Ref::new(Atom::known("other@host"), 0, &ids).unwrap())
    );
    for text in [
        "#Ref<5.1.2.3>",
        "#Ref<0.0.0.0>",
        "#Ref<0>",
        "#Ref<0.1.2.3.4.5.6>",
        "#Ref<0.x.2.3>",
        "#Ref<0.4294967296>",
        "not a reference",
    ] {
        assert!(RefKey::from_text(text, &node).is_none(), "{text}");
    }
}

#[test]
fn monitor_references_resolve_remote_channels() {
    use erly_crashdump::{Atom, LinkMonitorTarget, MonitorTarget, RefKey};
    let dump = from_bytes(include_bytes!("../fixtures/frame-refs.dump")).unwrap();
    let monitors = dump.link_monitors("<0.186.0>").unwrap();
    assert_eq!(monitors.len(), 1);
    let reference = "#Ref<0.0.23811.1208664848.1816723457.166320>";
    assert_eq!(monitors[0].reference, reference);
    assert_eq!(
        monitors[0].key,
        RefKey::from_text(reference, dump.local_node())
    );
    let local = erly_crashdump::Pid::new(dump.local_node().clone(), 120, 0, 1);
    assert_eq!(monitors[0].target, LinkMonitorTarget::Pid(local.clone()));
    assert_eq!(
        dump.processes.processes[0].monitors,
        vec![MonitorTarget::Pid(local)]
    );
    assert!(dump.link_monitors("<0.999.0>").is_none());
    let source = std::str::from_utf8(include_bytes!("../fixtures/frame-refs.dump")).unwrap();
    let source = source.replace(reference, "#Ref<5.1.2.3>").replace(
        "{to,<0.120.0>,",
        "{to,{ledger,'other@host'},#Ref<0.3.2.1>}, {to,<5.120.0>,",
    );
    for tag in ["visible_node", "hidden_node", "not_connected"] {
        let source = source.replace("=end", &format!("={tag}:5\nName: other@host\n=end"));
        let dump = from_bytes(source.as_bytes()).unwrap();
        let monitors = dump.link_monitors("<0.186.0>").unwrap();
        assert_eq!(monitors.len(), 2);
        assert_eq!(
            monitors[0].target,
            LinkMonitorTarget::Name {
                name: Atom::known("ledger"),
                node: Atom::known("other@host")
            }
        );
        assert_eq!(
            monitors[1].target,
            LinkMonitorTarget::Pid(erly_crashdump::Pid::new(
                Atom::known("other@host"),
                120,
                0,
                1
            ))
        );
        assert!(monitors[1].key.is_none());
        assert_eq!(monitors[1].reference, "#Ref<5.1.2.3>");
    }
    let dump = from_bytes(source.as_bytes()).unwrap();
    assert_eq!(
        dump.link_monitors("<0.186.0>").unwrap()[1].target,
        LinkMonitorTarget::Unresolved {
            channel: 5,
            id: 120,
            serial: 0
        }
    );
    let source = source.replace("Link list:", "Ignored:");
    assert!(
        from_bytes(source.as_bytes())
            .unwrap()
            .link_monitors("<0.186.0>")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn blank_peer_name_leaves_monitor_unresolved() {
    use erly_crashdump::LinkMonitorTarget;
    let source = std::str::from_utf8(include_bytes!("../fixtures/frame-refs.dump")).unwrap();
    let source = source
        .replace("{to,<0.120.0>,", "{to,<5.120.0>,")
        .replace("=end", "=visible_node:5\nName: \n=end");
    let dump = from_bytes(source.as_bytes()).unwrap();
    assert_eq!(
        dump.link_monitors("<0.186.0>").unwrap()[0].target,
        LinkMonitorTarget::Unresolved {
            channel: 5,
            id: 120,
            serial: 0
        }
    );
}

#[test]
fn blank_unquoted_monitor_names_are_skipped() {
    let source = std::str::from_utf8(include_bytes!("../fixtures/frame-refs.dump")).unwrap();
    for target in ["{,}", "{,other@host}", "{ledger,}", "{ , }"] {
        let source = source.replace("{to,<0.120.0>,", &format!("{{to,{target},"));
        let dump = from_bytes(source.as_bytes()).unwrap();
        assert!(
            dump.link_monitors("<0.186.0>").unwrap().is_empty(),
            "{target}"
        );
    }
}
