//! Private fixed-work controls for selected registry operations.

use super::*;

fn pid(id: u32) -> ErlPid {
    ErlPid::external(erly_symbols::Pid::new(
        Atom::known("nonode@nohost"),
        id,
        0,
        0,
    ))
}

fn call_fixture(
    case: &str,
    count: usize,
    name_width: usize,
) -> (
    SessionMap,
    ErlPid,
    MfaKey,
    Vec<Arc<SelectedTraceSessionHandle>>,
) {
    assert!(count > 0 && name_width <= 240);
    let tracee = pid(1);
    let tracer = pid(2);
    let key = MfaKey {
        module: format!("perf_{}", "m".repeat(name_width)),
        function: format!("call_{}", "f".repeat(name_width)),
        arity: 3,
    };
    let mut sessions = SessionMap::default();
    let mut handles = Vec::new();
    for id in 0..count {
        let id = u64::try_from(id).unwrap();
        if id != SESSION_DEFAULT {
            let identity = SelectedTraceSessionIdentity {
                id,
                name: Atom::known("perf-session"),
                weak_id: id,
            };
            let reference = Ref::external(
                erly_symbols::Ref::new(
                    Atom::known("nonode@nohost"),
                    0,
                    &[u32::try_from(id).unwrap()],
                )
                .unwrap(),
            );
            let handle = SelectedTraceSessionHandle::new(
                identity,
                reference,
                SelectedSessionTracer::Pid(tracer.clone()),
                |_| {},
            );
            sessions.0.insert(
                id,
                TraceRegistry {
                    selected_session_handle: Some(Arc::downgrade(&handle)),
                    ..TraceRegistry::default()
                },
            );
            handles.push(handle);
        }
        let reservation = sessions.reserve_selected_tracee(id, 1).unwrap();
        drop(
            sessions
                .publish_selected_tracee(
                    &reservation,
                    tracee.clone(),
                    SelectedTraceePublication::Set {
                        flags: crate::flags::TRACE_CALLS,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    },
                )
                .unwrap(),
        );
        drop(reservation);
        let row = sessions.0.get_mut(&id).unwrap();
        let function = MfaKey {
            arity: u32::MAX,
            ..key.clone()
        };
        let module = MfaKey {
            module: key.module.clone(),
            function: "$all$".into(),
            arity: u32::MAX,
        };
        let all = MfaKey {
            module: "$all$".into(),
            function: "$all$".into(),
            arity: u32::MAX,
        };
        match case {
            "empty" => {}
            "exact" => {
                row.local_patterns
                    .insert(key.clone(), MatchSpecValue::Enable);
            }
            "global-exact" => {
                row.patterns.insert(key.clone(), MatchSpecValue::Enable);
            }
            "function" => {
                row.local_patterns.insert(function, MatchSpecValue::Enable);
            }
            "module" => {
                row.local_patterns.insert(module, MatchSpecValue::Enable);
            }
            "all" => {
                row.local_patterns.insert(all, MatchSpecValue::Enable);
            }
            "miss" => {
                row.local_patterns.insert(
                    MfaKey {
                        module: "other".into(),
                        ..key.clone()
                    },
                    MatchSpecValue::Enable,
                );
                row.patterns.insert(
                    MfaKey {
                        function: "other".into(),
                        ..key.clone()
                    },
                    MatchSpecValue::Enable,
                );
            }
            "local-disabled" => {
                row.local_patterns
                    .insert(key.clone(), MatchSpecValue::Disable);
                row.local_patterns.insert(all, MatchSpecValue::Enable);
                row.patterns.insert(key.clone(), MatchSpecValue::Enable);
            }
            "global-disabled" => {
                row.patterns.insert(key.clone(), MatchSpecValue::Disable);
                row.patterns.insert(all, MatchSpecValue::Enable);
            }
            "both-surfaces" => {
                row.local_patterns.insert(module, MatchSpecValue::Enable);
                row.patterns.insert(key.clone(), MatchSpecValue::Enable);
            }
            _ => panic!("unknown call workload {case}"),
        }
    }
    (sessions, tracee, key, handles)
}

fn check_calls(
    sessions: &SessionMap,
    tracee: &ErlPid,
    key: &MfaKey,
    case: &str,
    count: usize,
) -> usize {
    let routes = sessions.selected_call_routes(tracee, &key.module, &key.function, key.arity);
    let expected = if matches!(case, "empty" | "miss" | "global-disabled") {
        0
    } else {
        count
    };
    assert_eq!(routes.len(), expected);
    println!(
        "retained_route_capacity_bytes={}",
        routes.capacity() * core::mem::size_of::<SelectedCallTraceRoute>()
    );
    let local = !matches!(case, "global-exact" | "local-disabled");
    for (index, route) in routes.iter().enumerate() {
        assert_eq!(
            route.session_id,
            if index == 0 {
                0
            } else {
                u64::try_from(count - index).unwrap()
            }
        );
        assert_eq!(route.local, local);
        assert_eq!(route.flags, crate::flags::TRACE_CALLS);
        assert!(matches!(route.pattern, SelectedCallTracePattern::Enable));
        assert!(
            matches!(&route.destination, SelectedTraceDestination::Process(destination) if destination == &pid(2))
        );
    }
    expected
}

#[test]
fn call_pattern_precedence_and_surface_tombstones() {
    for case in [
        "empty",
        "exact",
        "global-exact",
        "function",
        "module",
        "all",
        "miss",
        "local-disabled",
        "global-disabled",
        "both-surfaces",
    ] {
        let (sessions, tracee, key, _handles) = call_fixture(case, 8, 240);
        check_calls(&sessions, &tracee, &key, case, 8);
    }
}

#[test]
fn covering_pattern_chooses_the_first_present_key_on_each_surface() {
    let key = MfaKey {
        module: "m".into(),
        function: "f".into(),
        arity: 3,
    };
    let candidates = [
        key.clone(),
        MfaKey {
            arity: u32::MAX,
            ..key.clone()
        },
        MfaKey {
            module: "m".into(),
            function: "$all$".into(),
            arity: u32::MAX,
        },
        MfaKey {
            module: "$all$".into(),
            function: "$all$".into(),
            arity: u32::MAX,
        },
    ];
    for local in [true, false] {
        let mut registry = TraceRegistry::default();
        for candidate in &candidates {
            let surface = if local {
                &mut registry.local_patterns
            } else {
                &mut registry.patterns
            };
            surface.insert(candidate.clone(), MatchSpecValue::Enable);
        }
        for candidate in &candidates {
            let (selected, selected_local) =
                selected_covering_call_pattern(&registry, &key).unwrap();
            let surface = if local {
                &registry.local_patterns
            } else {
                &registry.patterns
            };
            assert!(std::ptr::eq(selected, surface.get(candidate).unwrap()));
            assert_eq!(selected_local, local);
            let surface = if local {
                &mut registry.local_patterns
            } else {
                &mut registry.patterns
            };
            surface.remove(candidate);
        }
        assert!(selected_covering_call_pattern(&registry, &key).is_none());
    }
}

#[test]
#[ignore = "fixed-work selected call pattern comparison"]
fn call_routes_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "exact".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(1, |v| v.parse::<usize>().unwrap());
    let width = std::env::var("DREAM_TRACE_NAME_WIDTH").map_or(8, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let (sessions, tracee, key, _handles) = call_fixture(&case, count, width);
    let expected = check_calls(&sessions, &tracee, &key, &case, count);
    let mut digest = 0;
    for _ in 0..iterations {
        let routes = sessions.selected_call_routes(&tracee, &key.module, &key.function, key.arity);
        digest += routes.len();
        drop(std::hint::black_box(routes));
    }
    assert_eq!(digest, iterations * expected);
    println!(
        "case={case} sessions={count} name_width={width} iterations={iterations} work_digest={digest}"
    );
}
