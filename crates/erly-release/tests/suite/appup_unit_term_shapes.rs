//! Unit tests: hand-constructed `Term` values for every instruction variant.
//!
//! Each test constructs a minimal top-level appup term containing the
//! instruction under test and asserts the produced `Instruction` shape.
//! Covers all eight documented `update` wire forms (spread over six tuple
//! arities: 2, 3, 4, 6, 7, 8) and every other instruction variant.

use erly_etf::Term;
use erly_release::appup::{
    ApplicationStartType, Change, CodeChangeMode, Instruction, ModType, PurgeKind, SuspendTarget,
    SuspendTimeout, SyncNodesSource, from_term,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn sym(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn proper_list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

/// Build a minimal 3-tuple appup term wrapping a single upgrade instruction.
fn appup_with_upgrade(instr: Term) -> Term {
    tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![charlist("0.9"), proper_list(vec![instr])])]),
        Term::Nil,
    ])
}

fn first_upgrade(term: Term) -> Instruction {
    let appup = from_term(term).expect("parse failed");
    assert_eq!(
        appup.upgrades.len(),
        1,
        "expected exactly one upgrade entry"
    );
    let entry = &appup.upgrades[0];
    assert_eq!(
        entry.instructions.len(),
        1,
        "expected exactly one instruction in the entry"
    );
    entry.instructions[0].clone()
}

// ---------------------------------------------------------------------------
// Bare-atom instructions
// ---------------------------------------------------------------------------

#[test]
fn test_point_of_no_return() {
    let t = appup_with_upgrade(atom("point_of_no_return"));
    assert_eq!(first_upgrade(t), Instruction::PointOfNoReturn);
}

#[test]
fn test_restart_new_emulator() {
    let t = appup_with_upgrade(atom("restart_new_emulator"));
    assert_eq!(first_upgrade(t), Instruction::RestartNewEmulator);
}

#[test]
fn test_restart_emulator() {
    let t = appup_with_upgrade(atom("restart_emulator"));
    assert_eq!(first_upgrade(t), Instruction::RestartEmulator);
}

#[test]
fn test_restart() {
    let t = appup_with_upgrade(atom("restart"));
    assert_eq!(first_upgrade(t), Instruction::Restart);
}

#[test]
fn test_reboot() {
    let t = appup_with_upgrade(atom("reboot"));
    assert_eq!(first_upgrade(t), Instruction::Reboot);
}

// ---------------------------------------------------------------------------
// update -- all eight wire forms (six tuple arities)
// ---------------------------------------------------------------------------

#[test]
fn test_update_2tuple() {
    // {update, mymod}
    let t = appup_with_upgrade(tuple(vec![atom("update"), atom("mymod")]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert_eq!(u.module, sym("mymod"));
        assert_eq!(u.mod_type, ModType::Dynamic);
        assert!(matches!(u.timeout, SuspendTimeout::Default));
        assert!(matches!(u.change, Change::Soft));
        assert_eq!(u.pre_purge, PurgeKind::BrutalPurge);
        assert_eq!(u.post_purge, PurgeKind::BrutalPurge);
        assert!(u.dep_modules.is_empty());
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_3tuple_supervisor() {
    // {update, mymod, supervisor}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        atom("supervisor"),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert_eq!(u.module, sym("mymod"));
        assert_eq!(u.mod_type, ModType::Static);
        assert!(matches!(u.timeout, SuspendTimeout::Default));
        assert!(matches!(u.change, Change::Advanced(ref extra) if *extra == Term::Nil));
        assert_eq!(u.pre_purge, PurgeKind::BrutalPurge);
        assert_eq!(u.post_purge, PurgeKind::BrutalPurge);
        assert!(u.dep_modules.is_empty());
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_3tuple_change_soft() {
    // {update, mymod, soft}
    let t = appup_with_upgrade(tuple(vec![atom("update"), atom("mymod"), atom("soft")]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert!(matches!(u.change, Change::Soft));
        assert!(u.dep_modules.is_empty());
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_3tuple_change_advanced() {
    // {update, mymod, {advanced, state_v2}}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        tuple(vec![atom("advanced"), atom("state_v2")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert!(matches!(u.change, Change::Advanced(_)));
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_3tuple_dep_modules() {
    // {update, mymod, [other_mod]}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        proper_list(vec![atom("other_mod")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert!(matches!(u.change, Change::Soft));
        assert_eq!(u.dep_modules, vec![sym("other_mod")]);
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_4tuple() {
    // {update, mymod, {advanced, extra}, [dep]}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        tuple(vec![atom("advanced"), atom("extra")]),
        proper_list(vec![atom("dep")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert!(matches!(u.change, Change::Advanced(_)));
        assert_eq!(u.dep_modules, vec![sym("dep")]);
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_6tuple() {
    // {update, mymod, soft, soft_purge, brutal_purge, [dep]}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        atom("soft"),
        atom("soft_purge"),
        atom("brutal_purge"),
        proper_list(vec![atom("dep")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert!(matches!(u.change, Change::Soft));
        assert_eq!(u.pre_purge, PurgeKind::SoftPurge);
        assert_eq!(u.post_purge, PurgeKind::BrutalPurge);
        assert_eq!(u.dep_modules, vec![sym("dep")]);
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_7tuple() {
    // {update, mymod, 5000, soft, brutal_purge, brutal_purge, []}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        Term::Integer(5000),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert_eq!(
            u.timeout,
            SuspendTimeout::Millis(std::num::NonZeroU64::new(5000).unwrap())
        );
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

#[test]
fn test_update_8tuple() {
    // {update, mymod, static, infinity, soft, brutal_purge, brutal_purge, []}
    let t = appup_with_upgrade(tuple(vec![
        atom("update"),
        atom("mymod"),
        atom("static"),
        atom("infinity"),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Update(u) = instr {
        assert_eq!(u.mod_type, ModType::Static);
        assert_eq!(u.timeout, SuspendTimeout::Infinity);
    } else {
        panic!("expected Update, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// load_module
// ---------------------------------------------------------------------------

#[test]
fn test_load_module_2tuple() {
    // {load_module, mod}
    let t = appup_with_upgrade(tuple(vec![atom("load_module"), atom("mod")]));
    let instr = first_upgrade(t);
    if let Instruction::LoadModule(l) = instr {
        assert_eq!(l.module, sym("mod"));
        assert_eq!(l.pre_purge, PurgeKind::BrutalPurge);
        assert_eq!(l.post_purge, PurgeKind::BrutalPurge);
        assert!(l.dep_modules.is_empty());
    } else {
        panic!("expected LoadModule, got {instr:?}");
    }
}

#[test]
fn test_load_module_3tuple_deps() {
    // {load_module, mod, [dep]}
    let t = appup_with_upgrade(tuple(vec![
        atom("load_module"),
        atom("mod"),
        proper_list(vec![atom("dep")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::LoadModule(l) = instr {
        assert_eq!(l.dep_modules, vec![sym("dep")]);
    } else {
        panic!("expected LoadModule, got {instr:?}");
    }
}

#[test]
fn test_load_module_5tuple() {
    // {load_module, mod, soft_purge, soft_purge, [dep]}
    let t = appup_with_upgrade(tuple(vec![
        atom("load_module"),
        atom("mod"),
        atom("soft_purge"),
        atom("soft_purge"),
        proper_list(vec![atom("dep")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::LoadModule(l) = instr {
        assert_eq!(l.pre_purge, PurgeKind::SoftPurge);
        assert_eq!(l.post_purge, PurgeKind::SoftPurge);
        assert_eq!(l.dep_modules, vec![sym("dep")]);
    } else {
        panic!("expected LoadModule, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// add_module / delete_module
// ---------------------------------------------------------------------------

#[test]
fn test_add_module_2tuple() {
    let t = appup_with_upgrade(tuple(vec![atom("add_module"), atom("newmod")]));
    let instr = first_upgrade(t);
    if let Instruction::AddModule(a) = instr {
        assert_eq!(a.module, sym("newmod"));
        assert!(a.dep_modules.is_empty());
    } else {
        panic!("expected AddModule, got {instr:?}");
    }
}

#[test]
fn test_add_module_3tuple() {
    let t = appup_with_upgrade(tuple(vec![
        atom("add_module"),
        atom("newmod"),
        proper_list(vec![atom("dep")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::AddModule(a) = instr {
        assert_eq!(a.dep_modules, vec![sym("dep")]);
    } else {
        panic!("expected AddModule, got {instr:?}");
    }
}

#[test]
fn test_delete_module_2tuple() {
    let t = appup_with_upgrade(tuple(vec![atom("delete_module"), atom("oldmod")]));
    let instr = first_upgrade(t);
    if let Instruction::DeleteModule(d) = instr {
        assert_eq!(d.module, sym("oldmod"));
        assert!(d.dep_modules.is_empty());
    } else {
        panic!("expected DeleteModule, got {instr:?}");
    }
}

#[test]
fn test_delete_module_3tuple_with_deps() {
    let t = appup_with_upgrade(tuple(vec![
        atom("delete_module"),
        atom("oldmod"),
        proper_list(vec![atom("dep_a"), atom("dep_b")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::DeleteModule(d) = instr {
        assert_eq!(d.module, sym("oldmod"));
        assert_eq!(d.dep_modules, vec![sym("dep_a"), sym("dep_b")]);
    } else {
        panic!("expected DeleteModule with deps, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// add_application / remove_application / restart_application
// ---------------------------------------------------------------------------

#[test]
fn test_add_application_2tuple() {
    let t = appup_with_upgrade(tuple(vec![atom("add_application"), atom("myapp")]));
    let instr = first_upgrade(t);
    if let Instruction::AddApplication(a) = instr {
        assert_eq!(a.application, sym("myapp"));
        assert_eq!(a.start_type, ApplicationStartType::Permanent);
    } else {
        panic!("expected AddApplication, got {instr:?}");
    }
}

#[test]
fn test_add_application_3tuple_transient() {
    let t = appup_with_upgrade(tuple(vec![
        atom("add_application"),
        atom("myapp"),
        atom("transient"),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::AddApplication(a) = instr {
        assert_eq!(a.start_type, ApplicationStartType::Transient);
    } else {
        panic!("expected AddApplication, got {instr:?}");
    }
}

#[test]
fn test_add_application_start_type_temporary() {
    let t = appup_with_upgrade(tuple(vec![
        atom("add_application"),
        atom("myapp"),
        atom("temporary"),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::AddApplication(a) = instr {
        assert_eq!(a.start_type, ApplicationStartType::Temporary);
    } else {
        panic!("expected AddApplication temporary, got {instr:?}");
    }
}

#[test]
fn test_add_application_start_type_load() {
    let t = appup_with_upgrade(tuple(vec![
        atom("add_application"),
        atom("myapp"),
        atom("load"),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::AddApplication(a) = instr {
        assert_eq!(a.start_type, ApplicationStartType::Load);
    } else {
        panic!("expected AddApplication, got {instr:?}");
    }
}

#[test]
fn test_add_application_start_type_none() {
    let t = appup_with_upgrade(tuple(vec![
        atom("add_application"),
        atom("myapp"),
        atom("none"),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::AddApplication(a) = instr {
        assert_eq!(a.start_type, ApplicationStartType::None);
    } else {
        panic!("expected AddApplication, got {instr:?}");
    }
}

#[test]
fn test_remove_application() {
    let t = appup_with_upgrade(tuple(vec![atom("remove_application"), atom("myapp")]));
    let instr = first_upgrade(t);
    assert!(
        matches!(instr, Instruction::RemoveApplication { application } if application == sym("myapp"))
    );
}

#[test]
fn test_restart_application() {
    let t = appup_with_upgrade(tuple(vec![atom("restart_application"), atom("myapp")]));
    let instr = first_upgrade(t);
    assert!(
        matches!(instr, Instruction::RestartApplication { application } if application == sym("myapp"))
    );
}

// ---------------------------------------------------------------------------
// Low-level: load_object_code
// ---------------------------------------------------------------------------

#[test]
fn test_load_object_code() {
    // {load_object_code, {myapp, "1.0", [mod_a, mod_b]}}
    let t = appup_with_upgrade(tuple(vec![
        atom("load_object_code"),
        tuple(vec![
            atom("myapp"),
            charlist("1.0"),
            proper_list(vec![atom("mod_a"), atom("mod_b")]),
        ]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::LoadObjectCode {
        application,
        vsn,
        modules,
    } = instr
    {
        assert_eq!(application, sym("myapp"));
        assert_eq!(vsn.0, "1.0");
        assert_eq!(modules, vec![sym("mod_a"), sym("mod_b")]);
    } else {
        panic!("expected LoadObjectCode, got {instr:?}");
    }
}

// OTP appup version fields are charlists; a binary is not a valid vsn.
// systools_rc.erl check_lib_vsn/1 guards `is_list(LibVsn)`; file:consult
// always returns a charlist. The Binary arm in parse_version_string was
// speculative and OTP-divergent.
#[test]
fn test_load_object_code_binary_vsn_is_rejected() {
    // {load_object_code, {myapp, <<"1.0">>, [mod_a]}}
    // Before the fix, the Binary arm in parse_version_string accepted this
    // and produced a spurious Ok; after the fix it must return an error.
    let t = appup_with_upgrade(tuple(vec![
        atom("load_object_code"),
        tuple(vec![
            atom("myapp"),
            Term::Binary(b"1.0".to_vec()),
            proper_list(vec![atom("mod_a")]),
        ]),
    ]));
    assert!(
        from_term(t).is_err(),
        "load_object_code with a binary vsn must be rejected; OTP requires a charlist"
    );
}

// ---------------------------------------------------------------------------
// Low-level: load / remove
// ---------------------------------------------------------------------------

#[test]
fn test_load_low() {
    // {load, {mymod, brutal_purge, soft_purge}}
    let t = appup_with_upgrade(tuple(vec![
        atom("load"),
        tuple(vec![
            atom("mymod"),
            atom("brutal_purge"),
            atom("soft_purge"),
        ]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Load(l) = instr {
        assert_eq!(l.module, sym("mymod"));
        assert_eq!(l.pre_purge, PurgeKind::BrutalPurge);
        assert_eq!(l.post_purge, PurgeKind::SoftPurge);
    } else {
        panic!("expected Load, got {instr:?}");
    }
}

#[test]
fn test_remove_low() {
    // {remove, {mymod, soft_purge, brutal_purge}}
    let t = appup_with_upgrade(tuple(vec![
        atom("remove"),
        tuple(vec![
            atom("mymod"),
            atom("soft_purge"),
            atom("brutal_purge"),
        ]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Remove(r) = instr {
        assert_eq!(r.module, sym("mymod"));
        assert_eq!(r.pre_purge, PurgeKind::SoftPurge);
        assert_eq!(r.post_purge, PurgeKind::BrutalPurge);
    } else {
        panic!("expected Remove, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// Low-level: purge / resume / stop / start
// ---------------------------------------------------------------------------

#[test]
fn test_purge() {
    let t = appup_with_upgrade(tuple(vec![
        atom("purge"),
        proper_list(vec![atom("mod_a"), atom("mod_b")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Purge(mods) = instr {
        assert_eq!(mods, vec![sym("mod_a"), sym("mod_b")]);
    } else {
        panic!("expected Purge, got {instr:?}");
    }
}

#[test]
fn test_resume() {
    let t = appup_with_upgrade(tuple(vec![
        atom("resume"),
        proper_list(vec![atom("mod_a")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Resume(mods) = instr {
        assert_eq!(mods, vec![sym("mod_a")]);
    } else {
        panic!("expected Resume, got {instr:?}");
    }
}

#[test]
fn test_stop() {
    let t = appup_with_upgrade(tuple(vec![atom("stop"), proper_list(vec![atom("mymod")])]));
    let instr = first_upgrade(t);
    assert_eq!(
        instr,
        Instruction::Stop(vec![sym("mymod")]),
        "stop must carry its module list"
    );
}

#[test]
fn test_start() {
    let t = appup_with_upgrade(tuple(vec![atom("start"), proper_list(vec![atom("mymod")])]));
    let instr = first_upgrade(t);
    assert_eq!(
        instr,
        Instruction::Start(vec![sym("mymod")]),
        "start must carry its module list"
    );
}

// ---------------------------------------------------------------------------
// Low-level: suspend
// ---------------------------------------------------------------------------

#[test]
fn test_suspend_bare_module() {
    let t = appup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![atom("mymod")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Suspend(targets) = instr {
        assert_eq!(targets.len(), 1);
        assert!(matches!(&targets[0], SuspendTarget::Module(m) if *m == sym("mymod")));
    } else {
        panic!("expected Suspend, got {instr:?}");
    }
}

#[test]
fn test_suspend_with_timeout() {
    // {suspend, [{mymod, 5000}]}
    let t = appup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![tuple(vec![atom("mymod"), Term::Integer(5000)])]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Suspend(targets) = instr {
        assert_eq!(targets.len(), 1);
        if let SuspendTarget::WithTimeout { module, timeout } = &targets[0] {
            assert_eq!(*module, sym("mymod"));
            assert_eq!(
                *timeout,
                SuspendTimeout::Millis(std::num::NonZeroU64::new(5000).unwrap())
            );
        } else {
            panic!("expected WithTimeout");
        }
    } else {
        panic!("expected Suspend, got {instr:?}");
    }
}

#[test]
fn test_suspend_infinity() {
    let t = appup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![tuple(vec![atom("mymod"), atom("infinity")])]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Suspend(targets) = instr {
        if let SuspendTarget::WithTimeout { timeout, .. } = &targets[0] {
            assert_eq!(*timeout, SuspendTimeout::Infinity);
        } else {
            panic!("expected WithTimeout");
        }
    } else {
        panic!("expected Suspend");
    }
}

// ---------------------------------------------------------------------------
// Low-level: code_change
// ---------------------------------------------------------------------------

#[test]
fn test_code_change_default_mode() {
    // {code_change, [{mymod, state_v2}]}
    let t = appup_with_upgrade(tuple(vec![
        atom("code_change"),
        proper_list(vec![tuple(vec![atom("mymod"), atom("state_v2")])]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::CodeChange { mode, targets } = instr {
        assert_eq!(mode, CodeChangeMode::Up);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].0, sym("mymod"));
    } else {
        panic!("expected CodeChange, got {instr:?}");
    }
}

#[test]
fn test_code_change_down_mode() {
    // {code_change, down, [{mymod, old_state}]}
    let t = appup_with_upgrade(tuple(vec![
        atom("code_change"),
        atom("down"),
        proper_list(vec![tuple(vec![atom("mymod"), atom("old_state")])]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::CodeChange { mode, .. } = instr {
        assert_eq!(mode, CodeChangeMode::Down);
    } else {
        panic!("expected CodeChange, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// Low-level: sync_nodes
// ---------------------------------------------------------------------------

#[test]
fn test_sync_nodes_explicit_list() {
    // {sync_nodes, my_id, [node_a, node_b]}
    let t = appup_with_upgrade(tuple(vec![
        atom("sync_nodes"),
        atom("my_id"),
        proper_list(vec![atom("node_a"), atom("node_b")]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::SyncNodes { nodes, .. } = instr {
        if let SyncNodesSource::Explicit(list) = nodes {
            assert_eq!(list, vec![sym("node_a"), sym("node_b")]);
        } else {
            panic!("expected Explicit");
        }
    } else {
        panic!("expected SyncNodes, got {instr:?}");
    }
}

#[test]
fn test_sync_nodes_mfa() {
    // {sync_nodes, my_id, {my_mod, get_nodes, []}}
    let t = appup_with_upgrade(tuple(vec![
        atom("sync_nodes"),
        atom("my_id"),
        tuple(vec![atom("my_mod"), atom("get_nodes"), Term::Nil]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::SyncNodes { nodes, .. } = instr {
        if let SyncNodesSource::Mfa {
            module,
            function,
            args,
        } = nodes
        {
            assert_eq!(module, sym("my_mod"));
            assert_eq!(function, sym("get_nodes"));
            assert!(args.is_empty());
        } else {
            panic!("expected Mfa");
        }
    } else {
        panic!("expected SyncNodes, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// Low-level: apply
// ---------------------------------------------------------------------------

#[test]
fn test_apply() {
    // {apply, {my_mod, my_fun, [arg1]}}
    let t = appup_with_upgrade(tuple(vec![
        atom("apply"),
        tuple(vec![
            atom("my_mod"),
            atom("my_fun"),
            proper_list(vec![atom("arg1")]),
        ]),
    ]));
    let instr = first_upgrade(t);
    if let Instruction::Apply {
        module,
        function,
        args,
    } = instr
    {
        assert_eq!(module, sym("my_mod"));
        assert_eq!(function, sym("my_fun"));
        assert_eq!(args.len(), 1);
    } else {
        panic!("expected Apply, got {instr:?}");
    }
}

// ---------------------------------------------------------------------------
// Version match parsing (string vs binary regex)
// ---------------------------------------------------------------------------

#[test]
fn test_version_match_exact() {
    let t = tuple(vec![
        charlist("2.0"),
        proper_list(vec![tuple(vec![
            charlist("1.0"),
            proper_list(vec![atom("restart_new_emulator")]),
        ])]),
        Term::Nil,
    ]);
    let appup = from_term(t).unwrap();
    assert_eq!(appup.current_vsn.0, "2.0");
    use erly_release::appup::VersionMatch;
    if let VersionMatch::Exact(v) = &appup.upgrades[0].from_or_to {
        assert_eq!(v.0, "1.0");
    } else {
        panic!("expected Exact version match");
    }
}

#[test]
fn test_version_match_regex() {
    let t = tuple(vec![
        charlist("2.0"),
        proper_list(vec![tuple(vec![
            Term::Binary(b"^1\\..*$".to_vec()),
            proper_list(vec![atom("restart_new_emulator")]),
        ])]),
        Term::Nil,
    ]);
    let appup = from_term(t).unwrap();
    use erly_release::appup::VersionMatch;
    if let VersionMatch::Regex(r) = &appup.upgrades[0].from_or_to {
        assert_eq!(r.0, b"^1\\..*$");
    } else {
        panic!("expected Regex version match");
    }
}

// ---------------------------------------------------------------------------
// Source-order preservation
// ---------------------------------------------------------------------------

#[test]
fn test_source_order_preserved() {
    // Multiple entries; the second one has a regex that would sort before
    // the first alphabetically, but must appear last in the output.
    let t = tuple(vec![
        charlist("3.0"),
        proper_list(vec![
            tuple(vec![
                charlist("2.0"),
                proper_list(vec![atom("restart_new_emulator")]),
            ]),
            tuple(vec![
                Term::Binary(b".*".to_vec()),
                proper_list(vec![atom("restart_new_emulator")]),
            ]),
        ]),
        Term::Nil,
    ]);
    let appup = from_term(t).unwrap();
    assert_eq!(appup.upgrades.len(), 2);
    assert!(matches!(
        &appup.upgrades[0].from_or_to,
        erly_release::appup::VersionMatch::Exact(_)
    ));
    assert!(matches!(
        &appup.upgrades[1].from_or_to,
        erly_release::appup::VersionMatch::Regex(_)
    ));
}
