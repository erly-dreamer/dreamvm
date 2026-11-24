use erly_etf::{Term, decode_with_prefix};
use erly_inspect::supervisor::{
    ChildModules, ChildSpecValidation, ChildState, ChildType, StartChildResult, SupervisorError,
    parse_check_childspecs_reply, parse_count_children_reply, parse_delete_child_reply,
    parse_get_callback_module_reply, parse_get_childspec_reply, parse_restart_child_reply,
    parse_start_child_reply, parse_stop_reply, parse_terminate_child_reply,
    parse_which_child_reply, parse_which_children_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/supervisor_oracle.toml");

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
    #[allow(dead_code)]
    strategy: String,
    children: String,
    setup_ops: String,
    bif: String,
    call_args: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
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

/// Parse a `name:type;...` children string into an ordered vec of
/// `(name, type_str)` pairs.
fn parse_children(children: &str) -> Vec<(&str, &str)> {
    if children.is_empty() {
        return vec![];
    }
    children
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|spec| {
            let mut parts = spec.splitn(2, ':');
            let name = parts.next().expect("child name");
            let typ = parts.next().expect("child type");
            (name, typ)
        })
        .collect()
}

/// Parse a `op:arg;...` setup_ops string into an ordered vec.
fn parse_setup_ops(setup_ops: &str) -> Vec<(&str, &str)> {
    if setup_ops.is_empty() {
        return vec![];
    }
    setup_ops
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|op| {
            let mut parts = op.splitn(2, ':');
            let verb = parts.next().expect("setup op verb");
            let arg = parts.next().unwrap_or("");
            (verb, arg)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn supervisor_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "which_children" => assert_which_children(entry, reply),
            "which_child" => assert_which_child(entry, reply),
            "check_childspecs" | "check_childspecs_auto" => {
                assert_eq!(
                    parse_check_childspecs_reply(reply, "supervisor:check_childspecs")
                        .expect("check_childspecs oracle"),
                    ChildSpecValidation::Valid
                );
            }
            "count_children" => assert_count_children(entry, reply),
            "get_childspec" => assert_get_childspec(entry, reply),
            "get_callback_module" => assert_get_callback_module(entry, reply),
            "start_child" => assert_start_child(entry, reply),
            "terminate_child" => assert_terminate_child(entry, reply),
            "delete_child" => assert_delete_child(entry, reply),
            "restart_child" => assert_restart_child(entry, reply),
            "stop" | "stop_with_reason" => {
                parse_stop_reply(reply, "supervisor:stop").unwrap_or_else(|error| {
                    panic!("{}: stop failed: {error:?}", entry.description)
                });
            }
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-BIF assertion helpers
// ---------------------------------------------------------------------------

fn assert_which_children(entry: &Entry, reply: Term) {
    let result =
        parse_which_children_reply(reply, "supervisor:which_children/1").unwrap_or_else(|e| {
            panic!(
                "{}: parse_which_children_reply failed: {e:?}",
                entry.description
            )
        });

    let children = parse_children(&entry.children);
    let setup_ops = parse_setup_ops(&entry.setup_ops);
    let terminated: Vec<&str> = setup_ops
        .iter()
        .filter(|(v, _)| *v == "terminate_child")
        .map(|(_, id)| *id)
        .collect();

    assert_eq!(
        result.len(),
        children.len(),
        "{}: which_children result length must match declared child count",
        entry.description
    );

    // Verify each declared child appears in the result with the right type.
    for (name, type_str) in &children {
        let found = result
            .iter()
            .find(|ci| matches!(&ci.id, Term::Atom(a) if a.as_str() == *name));
        let child_info = found.unwrap_or_else(|| {
            panic!(
                "{}: child {:?} missing from which_children result",
                entry.description, name
            )
        });

        // Verify type matches the declared type.
        let expected_type = if *type_str == "supervisor" {
            ChildType::Supervisor
        } else {
            ChildType::Worker
        };
        assert_eq!(
            child_info.child_type, expected_type,
            "{}: child {:?} has wrong type",
            entry.description, name
        );

        // Verify child state: terminated children are Undefined; others are Pid.
        let is_terminated = terminated.contains(name);
        if is_terminated {
            assert!(
                matches!(child_info.child, ChildState::Undefined),
                "{}: terminated child {:?} must have Undefined state, got {:?}",
                entry.description,
                name,
                child_info.child
            );
        } else {
            assert!(
                matches!(child_info.child, ChildState::Pid(_)),
                "{}: running child {:?} must have Pid state, got {:?}",
                entry.description,
                name,
                child_info.child
            );
        }

        // Modules: the probe uses oracle_child as the child start module.
        // OTP normalises the module list from the child spec's `modules` field.
        assert!(
            matches!(&child_info.modules, ChildModules::Static(ms) if !ms.is_empty()),
            "{}: child {:?} must have non-empty static module list",
            entry.description,
            name
        );
    }
}

fn assert_which_child(entry: &Entry, reply: Term) {
    let result = parse_which_child_reply(reply, "supervisor:which_child/2")
        .unwrap_or_else(|error| panic!("{}: which_child failed: {error:?}", entry.description));
    if entry.call_args == "no_such_child" {
        assert!(
            result.is_none(),
            "{}: missing child must decode as None",
            entry.description
        );
        return;
    }
    let child = result.unwrap_or_else(|| panic!("{}: child must be present", entry.description));
    assert!(
        matches!(&child.id, Term::Atom(atom) if atom.as_str() == entry.call_args),
        "{}: child id must match the requested id",
        entry.description
    );
    assert_eq!(child.child_type, ChildType::Worker);
    assert!(matches!(child.child, ChildState::Pid(_)));
}

fn assert_count_children(entry: &Entry, reply: Term) {
    let result =
        parse_count_children_reply(reply, "supervisor:count_children/1").unwrap_or_else(|e| {
            panic!(
                "{}: parse_count_children_reply failed: {e:?}",
                entry.description
            )
        });

    let children = parse_children(&entry.children);
    let setup_ops = parse_setup_ops(&entry.setup_ops);
    let terminated_count = setup_ops
        .iter()
        .filter(|(v, _)| *v == "terminate_child")
        .count();

    let worker_count = children.iter().filter(|(_, t)| *t == "worker").count() as u64;
    let sup_count = children.iter().filter(|(_, t)| *t == "supervisor").count() as u64;
    let total_specs = children.len() as u64;
    let expected_active = total_specs - terminated_count as u64;

    assert_eq!(
        result.specs, total_specs,
        "{}: count_children specs must equal declared child count",
        entry.description
    );
    assert_eq!(
        result.active, expected_active,
        "{}: count_children active must equal specs minus terminated",
        entry.description
    );
    assert_eq!(
        result.workers, worker_count,
        "{}: count_children workers must match declared worker count",
        entry.description
    );
    assert_eq!(
        result.supervisors, sup_count,
        "{}: count_children supervisors must match declared supervisor count",
        entry.description
    );
}

fn assert_get_childspec(entry: &Entry, reply: Term) {
    let result =
        parse_get_childspec_reply(reply, "supervisor:get_childspec/2").unwrap_or_else(|e| {
            panic!(
                "{}: parse_get_childspec_reply failed: {e:?}",
                entry.description
            )
        });

    let children = parse_children(&entry.children);
    let id = entry.call_args.as_str();
    let exists = children.iter().any(|(name, _)| *name == id);

    if exists {
        assert!(
            result.is_some(),
            "{}: get_childspec for existing id {:?} must return Some",
            entry.description,
            id
        );
        // The spec is opaque at v0.1; just assert it decoded to something.
        let spec = result.unwrap();
        assert!(
            !matches!(spec, Term::Atom(ref a) if a.as_str() == "undefined"),
            "{}: get_childspec must not return the 'undefined' atom",
            entry.description
        );
    } else {
        assert!(
            result.is_none(),
            "{}: get_childspec for absent id {:?} must return None",
            entry.description,
            id
        );
    }
}

fn assert_get_callback_module(entry: &Entry, reply: Term) {
    let result = parse_get_callback_module_reply(reply, "supervisor:get_callback_module/1")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_get_callback_module_reply failed: {e:?}",
                entry.description
            )
        });

    // The probe loads oracle_sup_cb as the callback module.
    assert_eq!(
        result.as_str(),
        "oracle_sup_cb",
        "{}: get_callback_module must return oracle_sup_cb",
        entry.description
    );
}

fn assert_start_child(entry: &Entry, reply: Term) {
    let result = parse_start_child_reply(reply, "supervisor:start_child/2").unwrap_or_else(|e| {
        panic!(
            "{}: parse_start_child_reply failed: {e:?}",
            entry.description
        )
    });

    // For simple_one_for_one start_child the child starts successfully.
    // timer:sleep(infinity) is the start function, so the child is a real pid.
    match result {
        StartChildResult::Started { child } => {
            assert!(
                child.is_some(),
                "{}: start_child on soo must return Some(pid), got None",
                entry.description
            );
        }
        other => panic!(
            "{}: expected StartChildResult::Started, got {:?}",
            entry.description, other
        ),
    }
}

fn assert_terminate_child(entry: &Entry, reply: Term) {
    parse_terminate_child_reply(reply, "supervisor:terminate_child/2").unwrap_or_else(|e| {
        panic!(
            "{}: parse_terminate_child_reply failed: {e:?}",
            entry.description
        )
    });
    // Ok(()) is the only successful outcome; reaching here is the assertion.
}

fn assert_delete_child(entry: &Entry, reply: Term) {
    let result = parse_delete_child_reply(reply, "supervisor:delete_child/2");

    let setup_ops = parse_setup_ops(&entry.setup_ops);
    let was_terminated = setup_ops
        .iter()
        .any(|(v, id)| *v == "terminate_child" && *id == entry.call_args);

    if was_terminated {
        // Child was terminated before the call; delete_child should succeed.
        result.unwrap_or_else(|e| {
            panic!(
                "{}: parse_delete_child_reply failed: {e:?}",
                entry.description
            )
        });
    } else {
        // Child is running; delete_child returns {error, running}.
        match result {
            Err(SupervisorError::ChildMutationFailed { .. }) => {}
            other => panic!(
                "{}: expected ChildMutationFailed for running child, got {:?}",
                entry.description, other
            ),
        }
    }
}

fn assert_restart_child(entry: &Entry, reply: Term) {
    let result =
        parse_restart_child_reply(reply, "supervisor:restart_child/2").unwrap_or_else(|e| {
            panic!(
                "{}: parse_restart_child_reply failed: {e:?}",
                entry.description
            )
        });

    // Child was terminated before the call; restart_child should return
    // Ok(RestartChildOk { child: Some(pid), info: None }).
    assert!(
        result.child.is_some(),
        "{}: restart_child must return Some(pid) for a restarted permanent child",
        entry.description
    );
}
