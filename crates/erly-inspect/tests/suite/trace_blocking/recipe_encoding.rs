use std::time::Duration;

use erly_etf::Term;
use erly_inspect::trace::blocking::_recipe_internals::{
    encode_receive_match_spec_call, encode_recipe_envelopes, encode_session_destroy_call,
    encode_trace_port_control_call, encode_trace_port_spec_call, encode_tracer_call,
};
use erly_inspect::trace::blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build the canonical single-clause match spec `[{'_', [], <body>}]`
/// shape used by every named [`PatternAction`] variant.
fn match_spec_with_body(body: Vec<Term>) -> Term {
    let body_term = if body.is_empty() {
        Term::Nil
    } else {
        list(body)
    };
    list(vec![Term::Tuple(vec![
        atom_term("_"),
        Term::Nil,
        body_term,
    ])])
}

fn dummy_pid() -> Pid {
    // `creation` non-zero per ADR 0012; `id`/`serial` arbitrary.
    Pid::new(Atom::known("dist@127.0.0.1"), 1, 0, 1)
}

#[test]
fn encodes_mfa_pattern_default_action_exported() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("lists"),
            function: Atom::known("seq"),
            arity: 2,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).expect("encode");
    assert_eq!(envs.len(), 2, "one tp + one p envelope");

    // First envelope: dbg:tp(lists, seq, 2, [{'_', [], []}])
    let tp = &envs[0];
    assert_eq!(tp.module.as_str(), "dbg");
    assert_eq!(tp.function.as_str(), "tp");
    assert_eq!(tp.label, "dbg:tp");
    assert_eq!(
        tp.args,
        list(vec![
            atom_term("lists"),
            atom_term("seq"),
            Term::SmallInteger(2),
            match_spec_with_body(Vec::new()),
        ])
    );

    // Second envelope: dbg:p(all, [c]) (call default applied because
    // patterns_present and flags is empty)
    let p = &envs[1];
    assert_eq!(p.module.as_str(), "dbg");
    assert_eq!(p.function.as_str(), "p");
    assert_eq!(p.label, "dbg:p");
    assert_eq!(
        p.args,
        list(vec![atom_term("all"), list(vec![atom_term("c")])])
    );
}

#[test]
fn encodes_return_trace_action() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::ReturnTrace,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    assert_eq!(
        envs[0].args,
        list(vec![
            atom_term("m"),
            atom_term("f"),
            Term::SmallInteger(1),
            match_spec_with_body(vec![Term::Tuple(vec![atom_term("return_trace")])]),
        ])
    );
}

#[test]
fn encodes_exception_trace_action() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 0,
            action: PatternAction::ExceptionTrace,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    assert_eq!(
        envs[0].args,
        list(vec![
            atom_term("m"),
            atom_term("f"),
            Term::SmallInteger(0),
            match_spec_with_body(vec![Term::Tuple(vec![atom_term("exception_trace")])]),
        ])
    );
}

#[test]
fn encodes_local_scope_uses_tpl() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Default,
            scope: PatternScope::Local,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    assert_eq!(envs[0].function.as_str(), "tpl");
    assert_eq!(envs[0].label, "dbg:tpl");
}

#[test]
fn encodes_module_wildcard_pattern() {
    let recipe = Recipe {
        patterns: vec![Pattern::ModuleWildcard {
            module: Atom::known("foo"),
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    // dbg:tp(foo, '_', '_', [{'_', [], []}])
    assert_eq!(
        envs[0].args,
        list(vec![
            atom_term("foo"),
            atom_term("_"),
            atom_term("_"),
            match_spec_with_body(Vec::new()),
        ])
    );
}

#[test]
fn encodes_function_wildcard_pattern() {
    let recipe = Recipe {
        patterns: vec![Pattern::FunctionWildcard {
            module: Atom::known("foo"),
            function: Atom::known("bar"),
            action: PatternAction::ReturnTrace,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    // dbg:tp(foo, bar, '_', [{'_', [], [{return_trace}]}])
    assert_eq!(
        envs[0].args,
        list(vec![
            atom_term("foo"),
            atom_term("bar"),
            atom_term("_"),
            match_spec_with_body(vec![Term::Tuple(vec![atom_term("return_trace")])]),
        ])
    );
}

#[test]
fn function_wildcard_local_scope_uses_tpl() {
    let recipe = Recipe {
        patterns: vec![Pattern::FunctionWildcard {
            module: Atom::known("foo"),
            function: Atom::known("bar"),
            action: PatternAction::Default,
            scope: PatternScope::Local,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    assert_eq!(envs[0].function.as_str(), "tpl");
}

#[test]
fn encodes_raw_action_verbatim() {
    // The raw literal deliberately differs from every named action's
    // encoding (Default emits an empty body; ReturnTrace emits
    // [{return_trace}]; ExceptionTrace emits [{exception_trace}]), so the
    // byte-for-byte equality below can only pass if the caller's list is
    // forwarded verbatim rather than substituted by a named action.
    let raw = list(vec![Term::Tuple(vec![
        atom_term("_"),
        Term::Nil,
        list(vec![Term::Tuple(vec![
            atom_term("message"),
            atom_term("captured"),
        ])]),
    ])]);
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Raw(raw.clone()),
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    let action = match &envs[0].args {
        Term::List { elements, .. } => elements.last().cloned().unwrap(),
        _ => panic!("expected list args"),
    };
    assert_eq!(action, raw);
}

#[test]
fn encodes_every_dbg_builtin_alias_verbatim() {
    for alias in [
        "c",
        "x",
        "cx",
        "caller_trace",
        "exception_trace",
        "caller_exception_trace",
    ] {
        let raw = atom_term(alias);
        let recipe = Recipe {
            patterns: vec![Pattern::Mfa {
                module: Atom::known("m"),
                function: Atom::known("f"),
                arity: 1,
                action: PatternAction::Raw(raw.clone()),
                scope: PatternScope::Exported,
            }],
            processes: ProcessSelector::All,
            flags: ProcessFlags::default(),
            limits: Limits {
                max_events: None,
                max_duration: None,
                read_timeout: None,
            },
        };

        let envs = encode_recipe_envelopes(&recipe).expect("built-in alias should encode");
        let action = match &envs[0].args {
            Term::List { elements, .. } => elements.last().expect("tp action"),
            _ => panic!("expected list args"),
        };
        assert_eq!(action, &raw, "alias {alias}");
    }
}

#[test]
fn rejects_raw_action_with_unknown_atom_alias() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Raw(atom_term("unknown_pattern")),
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };

    let error = encode_recipe_envelopes(&recipe).unwrap_err();
    assert!(matches!(
        error,
        erly_inspect::trace::blocking::TraceClientError::InvalidRecipe(_)
    ));
}

#[test]
fn rejects_raw_action_with_non_list_body() {
    let raw = Term::SmallInteger(42); // bare integer is not a match spec
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Raw(raw),
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let err = encode_recipe_envelopes(&recipe).unwrap_err();
    assert!(matches!(
        err,
        erly_inspect::trace::blocking::TraceClientError::InvalidRecipe(_)
    ));
}

/// `Pattern::Raw(Term::Nil)` is the empty match spec `[]`. OTP treats an
/// empty match spec as `true` (tracing enabled, any match specification
/// removed; lib/kernel/src/trace.erl MatchSpec docs) and dbg's lint
/// accepts it (`lint_tp([])`), so validation must forward it verbatim
/// instead of rejecting it.
#[test]
fn forwards_raw_action_nil_as_empty_match_spec() {
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Raw(Term::Nil),
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    let action = match &envs[0].args {
        Term::List { elements, .. } => elements.last().cloned().unwrap(),
        _ => panic!("expected list args"),
    };
    assert_eq!(action, Term::Nil);
}

/// A constructed `Term::List` with no elements and a `Nil` tail is the
/// same empty match spec as `Term::Nil` (ETF encodes both as `NIL_EXT`),
/// so both representations must be forwarded verbatim.
#[test]
fn forwards_raw_action_constructed_empty_list() {
    let raw = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 1,
            action: PatternAction::Raw(raw.clone()),
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    let action = match &envs[0].args {
        Term::List { elements, .. } => elements.last().cloned().unwrap(),
        _ => panic!("expected list args"),
    };
    assert_eq!(action, raw);
}

#[test]
fn rejects_mfa_arity_above_otp_limit() {
    // OTP caps function arity at 255 (erl_term.h line 403: "arity and number
    // of free variables are both limited to 255"). An arity of 256 or above
    // is not a valid BEAM function arity; encoding it would produce a
    // negative Term::Integer for values above i32::MAX due to the u32->i32
    // cast in integer_term. Validation must reject before encoding.
    for invalid_arity in [256u32, 1000, u32::MAX] {
        let recipe = Recipe {
            patterns: vec![Pattern::Mfa {
                module: Atom::known("m"),
                function: Atom::known("f"),
                arity: invalid_arity,
                action: PatternAction::Default,
                scope: PatternScope::Exported,
            }],
            processes: ProcessSelector::All,
            flags: ProcessFlags::default(),
            limits: Limits {
                max_events: None,
                max_duration: None,
                read_timeout: None,
            },
        };
        let err = recipe.validate().unwrap_err();
        assert!(
            matches!(
                err,
                erly_inspect::trace::blocking::TraceClientError::InvalidRecipe(_)
            ),
            "expected InvalidRecipe for arity {invalid_arity}, got {err:?}"
        );
        assert!(encode_recipe_envelopes(&recipe).is_err());
    }
}

#[test]
fn encodes_existing_and_new_process_selectors() {
    for (selector, expected_atom) in [
        (ProcessSelector::Existing, "existing"),
        (ProcessSelector::New, "new"),
    ] {
        let recipe = Recipe {
            patterns: vec![Pattern::Mfa {
                module: Atom::known("m"),
                function: Atom::known("f"),
                arity: 0,
                action: PatternAction::Default,
                scope: PatternScope::Exported,
            }],
            processes: selector,
            flags: ProcessFlags::default(),
            limits: Limits {
                max_events: None,
                max_duration: None,
                read_timeout: None,
            },
        };
        let envs = encode_recipe_envelopes(&recipe).unwrap();
        let p_args = &envs[1].args;
        match p_args {
            Term::List { elements, .. } => {
                assert_eq!(elements[0], atom_term(expected_atom));
            }
            _ => panic!("expected list"),
        }
    }
}

#[test]
fn encodes_pid_selector_as_one_p_call_per_pid() {
    let pid_a = dummy_pid();
    let pid_b = Pid::new(Atom::known("dist@127.0.0.1"), 2, 0, 1);
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 0,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::Pids(vec![pid_a.clone(), pid_b.clone()]),
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    // 1 tp + 2 p calls
    assert_eq!(envs.len(), 3);
    assert_eq!(envs[0].function.as_str(), "tp");
    assert_eq!(envs[1].function.as_str(), "p");
    assert_eq!(envs[2].function.as_str(), "p");
    let p1_args = match &envs[1].args {
        Term::List { elements, .. } => elements.clone(),
        _ => panic!("expected list"),
    };
    assert_eq!(p1_args[0], Term::Pid(pid_a));
    let p2_args = match &envs[2].args {
        Term::List { elements, .. } => elements.clone(),
        _ => panic!("expected list"),
    };
    assert_eq!(p2_args[0], Term::Pid(pid_b));
}

#[test]
fn rejects_empty_pid_selector() {
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::Pids(Vec::new()),
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };

    let error = encode_recipe_envelopes(&recipe).unwrap_err();
    match error {
        erly_inspect::trace::blocking::TraceClientError::InvalidRecipe(message) => {
            assert_eq!(message, "ProcessSelector::Pids must not be empty");
        }
        other => panic!("expected InvalidRecipe, got {other:?}"),
    }
}

#[test]
fn process_flags_emit_full_atom_set() {
    let flags = ProcessFlags {
        call: true,
        send: true,
        recv: true,
        procs: true,
        running: true,
        garbage_collection: true,
        timestamp: true,
        arity: true,
    };
    let term = flags.to_term(true);
    let elements = match &term {
        Term::List { elements, .. } => elements,
        other => panic!("expected list, got {other:?}"),
    };
    let strs: Vec<String> = elements
        .iter()
        .map(|t| match t {
            Term::Atom(a) => a.as_str().to_string(),
            other => panic!("expected atom, got {other:?}"),
        })
        .collect();
    assert_eq!(
        strs,
        vec![
            "c",
            "s",
            "r",
            "p",
            "running",
            "garbage_collection",
            "timestamp",
            "arity"
        ]
    );
}

#[test]
fn process_flags_to_term_defaults_c_only_when_patterns_present_and_no_event_flag() {
    let event_cases = [
        ("none", ProcessFlags::default(), None),
        (
            "call",
            ProcessFlags {
                call: true,
                ..Default::default()
            },
            Some("c"),
        ),
        (
            "send",
            ProcessFlags {
                send: true,
                ..Default::default()
            },
            Some("s"),
        ),
        (
            "recv",
            ProcessFlags {
                recv: true,
                ..Default::default()
            },
            Some("r"),
        ),
        (
            "procs",
            ProcessFlags {
                procs: true,
                ..Default::default()
            },
            Some("p"),
        ),
        (
            "running",
            ProcessFlags {
                running: true,
                ..Default::default()
            },
            Some("running"),
        ),
        (
            "garbage_collection",
            ProcessFlags {
                garbage_collection: true,
                ..Default::default()
            },
            Some("garbage_collection"),
        ),
    ];

    for (name, base, event_atom) in event_cases {
        for (timestamp, arity) in [(false, false), (true, false), (false, true), (true, true)] {
            for patterns_present in [false, true] {
                let flags = ProcessFlags {
                    timestamp,
                    arity,
                    ..base
                };
                let mut expected: Vec<&str> = Vec::new();
                if let Some(atom) = event_atom {
                    expected.push(atom);
                } else if patterns_present {
                    expected.push("c");
                }
                if timestamp {
                    expected.push("timestamp");
                }
                if arity {
                    expected.push("arity");
                }
                let expected_term = if expected.is_empty() {
                    Term::Nil
                } else {
                    list(expected.into_iter().map(atom_term).collect())
                };
                assert_eq!(
                    flags.to_term(patterns_present),
                    expected_term,
                    "flag={name} timestamp={timestamp} arity={arity} patterns_present={patterns_present}"
                );
            }
        }
    }
}

#[test]
fn empty_flags_with_no_patterns_is_nil() {
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    // Just one p envelope; no tp.
    assert_eq!(envs.len(), 1);
    let p = &envs[0];
    assert_eq!(
        p.args,
        list(vec![atom_term("all"), Term::Nil /* empty flags */])
    );
}

#[test]
fn encodes_trace_port_spec_call() {
    let env = encode_trace_port_spec_call();
    assert_eq!(env.module.as_str(), "dbg");
    assert_eq!(env.function.as_str(), "trace_port");
    assert_eq!(env.args, list(vec![atom_term("ip"), Term::SmallInteger(0)]));
}

#[test]
fn encodes_trace_port_control_call() {
    let env = encode_trace_port_control_call(Atom::known("target@host"));
    assert_eq!(env.function.as_str(), "trace_port_control");
    assert_eq!(
        env.args,
        list(vec![atom_term("target@host"), atom_term("get_listen_port")])
    );
}

#[test]
fn encodes_tracer_call_carries_port_fun_verbatim() {
    // We treat the port-fun term opaquely; an atom suffices for the test.
    let port_fun = atom_term("opaque_port_fun");
    let env = encode_tracer_call(port_fun.clone());
    assert_eq!(env.module.as_str(), "dbg");
    assert_eq!(env.function.as_str(), "tracer");
    assert_eq!(env.args, list(vec![atom_term("port"), port_fun]));
}

#[test]
fn encodes_session_destroy_call_for_the_acquired_dbg_server() {
    let dbg_server = Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1);
    let env = encode_session_destroy_call(&dbg_server);
    assert_eq!(env.module.as_str(), "dbg");
    assert_eq!(env.function.as_str(), "session_destroy");
    assert_eq!(env.label, "dbg:session_destroy");
    assert_eq!(env.args, list(vec![Term::Pid(dbg_server)]));
}

#[test]
fn limits_constructor_rejects_read_timeout_above_max_duration() {
    let limits = Limits {
        max_events: None,
        max_duration: Some(Duration::from_secs(5)),
        read_timeout: Some(Duration::from_secs(10)),
    };
    let err = limits.validate().unwrap_err();
    assert!(matches!(
        err,
        erly_inspect::trace::blocking::TraceClientError::InvalidRecipe(_)
    ));
}

#[test]
fn limits_constructor_accepts_read_timeout_equal_to_max_duration() {
    let limits = Limits {
        max_events: None,
        max_duration: Some(Duration::from_secs(5)),
        read_timeout: Some(Duration::from_secs(5)),
    };
    limits.validate().unwrap();
}

#[test]
fn limits_constructor_accepts_max_duration_with_no_read_timeout() {
    let limits = Limits {
        max_events: None,
        max_duration: Some(Duration::from_secs(5)),
        read_timeout: None,
    };
    limits.validate().unwrap();
}

#[test]
fn limits_default_is_safe_pull_with_no_caps() {
    let d = Limits::default();
    assert!(d.read_timeout.is_some());
    assert_eq!(d.max_events, None);
    assert_eq!(d.max_duration, None);
    d.validate().unwrap();
}

#[test]
fn encode_receive_match_spec_call_shape() {
    // dbg:tpe('receive', [{ ['$1', '_', '_'], [], [{message, '$1'}] }])
    // Head pattern binds Node (args[0]); after install, the match-spec
    // result of the receive-trace tuple is the Node atom. For the after-N
    // timeout branch, Node == clock_service; for real receives, Node is
    // the actual node atom.
    let env = encode_receive_match_spec_call();
    assert_eq!(env.module.as_str(), "dbg");
    assert_eq!(env.function.as_str(), "tpe");
    assert_eq!(env.label, "dbg:tpe");

    // Args should be a list of 2: ['receive', MatchSpec]
    let args_elements = match &env.args {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements.clone()
        }
        other => panic!("expected list args, got {other:?}"),
    };
    assert_eq!(args_elements.len(), 2, "two args: event atom, spec");

    // First arg: atom 'receive'
    assert_eq!(args_elements[0], atom_term("receive"));

    // Second arg: the match spec -- one-element list
    let spec_elements = match &args_elements[1] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements.clone()
        }
        other => panic!("expected spec list, got {other:?}"),
    };
    assert_eq!(spec_elements.len(), 1, "one clause in the match spec");

    // The single clause is a 3-tuple {Head, Guard, Body}
    let clause_elements = match &spec_elements[0] {
        Term::Tuple(els) => els.clone(),
        other => panic!("expected tuple clause, got {other:?}"),
    };
    assert_eq!(clause_elements.len(), 3);

    // Head: list ['$1', '_', '_'] -- binds Node (args[0])
    let head_elements = match &clause_elements[0] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements.clone()
        }
        other => panic!("expected head list, got {other:?}"),
    };
    assert_eq!(head_elements.len(), 3);
    assert_eq!(head_elements[0], atom_term("$1")); // Node bound to '$1'
    assert_eq!(head_elements[1], atom_term("_")); // Sender (ignored)
    assert_eq!(head_elements[2], atom_term("_")); // Msg (ignored in head)

    // Guard: []
    assert_eq!(clause_elements[1], Term::Nil);

    // Body: [{message, '$1'}]
    let body_elements = match &clause_elements[2] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements.clone()
        }
        other => panic!("expected body list, got {other:?}"),
    };
    assert_eq!(body_elements.len(), 1);
    assert_eq!(
        body_elements[0],
        Term::Tuple(vec![atom_term("message"), atom_term("$1")])
    );
}

#[test]
fn arity_255_encodes_as_small_integer() {
    // 255 is the OTP cap (erl_term.h: "arity and number of free variables
    // are both limited to 255"). It sits exactly at the SmallInteger
    // boundary and must encode as SMALL_INTEGER_EXT, not INTEGER_EXT.
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("m"),
            function: Atom::known("f"),
            arity: 255,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        },
    };
    let envs = encode_recipe_envelopes(&recipe).unwrap();
    let arity_term = match &envs[0].args {
        Term::List { elements, .. } => elements[2].clone(),
        _ => panic!("expected list"),
    };
    assert!(matches!(arity_term, Term::SmallInteger(255)));
}
