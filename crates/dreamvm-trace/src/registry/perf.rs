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
            sessions.sessions.insert(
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
                        flags: if case == "untraced" {
                            crate::flags::TRACE_PROCS
                        } else {
                            crate::flags::TRACE_CALLS
                        },
                        association: SelectedTraceeAssociation::Direct(
                            if case == "module-tracer" {
                                SelectedTraceDestination::Module {
                                    module: Atom::known("perf_tracer"),
                                    state: OwnedTerm::portable_atom(Atom::known("retained_state")),
                                }
                            } else {
                                SelectedTraceDestination::Process(tracer.clone())
                            },
                        ),
                    },
                )
                .unwrap(),
        );
        drop(reservation);
        let row = sessions.sessions.get_mut(&id).unwrap();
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
            "exact" | "untraced" | "module-tracer" => {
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
    let expected = if matches!(case, "empty" | "miss" | "global-disabled" | "untraced") {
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
        if case == "module-tracer" {
            let SelectedTraceDestination::Module { module, state } = &route.destination else {
                panic!("retained module destination");
            };
            assert_eq!(module.as_str(), "perf_tracer");
            assert_eq!(state.as_portable_atom().unwrap().as_str(), "retained_state");
        } else {
            assert!(
                matches!(&route.destination, SelectedTraceDestination::Process(destination) if destination == &pid(2))
            );
        }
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
        "untraced",
        "module-tracer",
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

struct MarkerProgram;
impl SelectedTraceMatchProgram for MarkerProgram {
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
    fn source_for_trace_info(&self) -> OwnedTerm {
        OwnedTerm::portable_nil()
    }
}

#[test]
fn wildcard_disables_stop_only_their_surface_and_preserve_program_identity() {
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
    let marker = Arc::new(MarkerProgram);
    for disabled in &candidates {
        let mut registry = TraceRegistry::default();
        registry
            .local_patterns
            .insert(candidates[3].clone(), MatchSpecValue::Enable);
        registry
            .local_patterns
            .insert(disabled.clone(), MatchSpecValue::Disable);
        registry.patterns.insert(
            key.clone(),
            MatchSpecValue::MatchSpec(SelectedTraceMatchProgramRef::new(marker.clone())),
        );
        let (value, local) = selected_covering_call_pattern(&registry, &key).unwrap();
        assert!(!local);
        let MatchSpecValue::MatchSpec(program) = value else {
            panic!("global program survives local disable");
        };
        let retained = program.downcast_arc::<MarkerProgram>().unwrap();
        assert!(Arc::ptr_eq(&retained, &marker));
        registry.local_patterns.clear();
        registry.patterns.clear();
        registry
            .patterns
            .insert(candidates[3].clone(), MatchSpecValue::Enable);
        registry
            .patterns
            .insert(disabled.clone(), MatchSpecValue::Disable);
        assert!(selected_covering_call_pattern(&registry, &key).is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "shared-registry reader comparison"]
fn call_routes_threaded_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "exact".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(64, |v| v.parse::<usize>().unwrap());
    let width =
        std::env::var("DREAM_TRACE_NAME_WIDTH").map_or(240, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let (sessions, tracee, key, _handles) = call_fixture(&case, count, width);
    let expected = check_calls(&sessions, &tracee, &key, &case, count);
    let sessions = std::sync::RwLock::new(sessions);
    let ready = std::sync::Barrier::new(2);
    let digest = std::thread::scope(|threads| {
        let workers = (0..2)
            .map(|worker| {
                let sessions = &sessions;
                let tracee = &tracee;
                let key = &key;
                let ready = &ready;
                threads.spawn(move || {
                    let task = std::fs::read_link("/proc/thread-self").unwrap();
                    let affinity = std::process::Command::new("taskset")
                        .args(["-pc", &(2 + worker).to_string()])
                        .arg(task.file_name().unwrap())
                        .output()
                        .unwrap();
                    assert!(affinity.status.success(), "{affinity:?}");
                    ready.wait();
                    let mut digest = 0;
                    for _ in 0..iterations {
                        let routes = sessions.read().unwrap().selected_call_routes(
                            tracee,
                            &key.module,
                            &key.function,
                            key.arity,
                        );
                        digest += routes.len();
                        drop(std::hint::black_box(routes));
                    }
                    digest
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(digest, 2 * iterations * expected);
    println!("case={case} workers=2 sessions={count} iterations={iterations} work_digest={digest}");
}

fn link_fixture(
    case: &str,
    count: usize,
) -> (
    SessionMap,
    ErlPid,
    SelectedLinkTraceInheritance,
    Vec<Arc<SelectedTraceSessionHandle>>,
) {
    let (mut sessions, tracee, _key, handles) = call_fixture("empty", count, 8);
    for (&id, row) in &mut sessions.sessions {
        let flags = &mut row.selected_tracees.get_mut(&tracee).unwrap().0;
        *flags |= crate::flags::TRACE_PROCS;
        if case == "persistent" {
            *flags |= crate::flags::TRACE_SOL;
        } else if case == "oneshot" || case == "sparse" && id == SESSION_DEFAULT {
            *flags |= crate::flags::TRACE_SOL | crate::flags::TRACE_SOL1;
        } else {
            assert_eq!(case, "sparse");
        }
    }
    let inheritance = sessions
        .prepare_selected_link_trace_source(&tracee)
        .unwrap();
    assert_eq!(
        inheritance.changes.len(),
        if case == "sparse" { 1 } else { count }
    );
    println!(
        "retained_change_capacity_bytes={}",
        inheritance.changes.capacity() * core::mem::size_of::<SelectedLinkTraceChange>()
    );
    (sessions, tracee, inheritance, handles)
}

fn link_iteration(
    sessions: &mut SessionMap,
    tracee: &ErlPid,
    inheritance: &SelectedLinkTraceInheritance,
    case: &str,
) -> u32 {
    // Preserve the scalar baseline calculation; the candidate consumes unit.
    std::hint::black_box(sessions.prepare_selected_link_trace_source_clear(tracee, inheritance))
        .unwrap();
    let flags = sessions.commit_selected_link_trace_source(tracee, inheritance);
    let expected = crate::flags::TRACE_CALLS
        | crate::flags::TRACE_PROCS
        | if case == "persistent" {
            crate::flags::TRACE_SOL
        } else {
            0
        };
    assert_eq!(flags, expected);
    for change in &inheritance.changes {
        sessions
            .sessions
            .get_mut(&change.session_id)
            .unwrap()
            .selected_tracees
            .get_mut(tracee)
            .unwrap()
            .0 |= change.flags_off;
    }
    flags
}

#[test]
#[ignore = "fixed-work link validation and commit comparison"]
fn link_source_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "oneshot".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0 && matches!(case.as_str(), "oneshot" | "persistent" | "sparse"));
    let (mut sessions, tracee, inheritance, _handles) = link_fixture(&case, count);
    let mut digest = 0u64;
    for _ in 0..iterations {
        digest += u64::from(link_iteration(&mut sessions, &tracee, &inheritance, &case));
    }
    println!("case={case} sessions={count} iterations={iterations} work_digest={digest}");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "contended link validation and commit comparison"]
fn link_source_threaded_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "oneshot".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(64, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0 && matches!(case.as_str(), "oneshot" | "persistent" | "sparse"));
    let (sessions, tracee, inheritance, _handles) = link_fixture(&case, count);
    let sessions = std::sync::Mutex::new(sessions);
    let ready = std::sync::Barrier::new(2);
    let digest = std::thread::scope(|threads| {
        let workers = (0..2)
            .map(|worker| {
                let sessions = &sessions;
                let tracee = &tracee;
                let inheritance = &inheritance;
                let ready = &ready;
                let case = &case;
                threads.spawn(move || {
                    let task = std::fs::read_link("/proc/thread-self").unwrap();
                    let affinity = std::process::Command::new("taskset")
                        .args(["-pc", &(2 + worker).to_string()])
                        .arg(task.file_name().unwrap())
                        .output()
                        .unwrap();
                    assert!(affinity.status.success(), "{affinity:?}");
                    ready.wait();
                    let mut digest = 0u64;
                    for _ in 0..iterations {
                        let mut sessions = sessions.lock().unwrap();
                        digest +=
                            u64::from(link_iteration(&mut sessions, tracee, inheritance, case));
                    }
                    digest
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<u64>()
    });
    println!("case={case} workers=2 sessions={count} iterations={iterations} work_digest={digest}");
}

#[test]
fn link_source_clear_refuses_changed_membership_and_commits_all_live_flags_once() {
    let (mut sessions, tracee, inheritance, _handles) = link_fixture("sparse", 8);
    let before_revision = sessions.publication_revision;
    let registration = &mut sessions
        .sessions
        .get_mut(&SESSION_DEFAULT)
        .unwrap()
        .selected_tracees
        .get_mut(&tracee)
        .unwrap()
        .2;
    let order = registration.registration_order;
    registration.registration_order += 1;
    assert!(matches!(
        sessions.prepare_selected_link_trace_source_clear(&tracee, &inheritance),
        Err(SelectedTraceePublicationRejection::MissingSession)
    ));
    assert_eq!(sessions.publication_revision, before_revision);
    assert_ne!(
        sessions.sessions[&SESSION_DEFAULT].selected_tracees[&tracee].0 & crate::flags::TRACE_SOL1,
        0
    );
    sessions
        .sessions
        .get_mut(&SESSION_DEFAULT)
        .unwrap()
        .selected_tracees
        .get_mut(&tracee)
        .unwrap()
        .2
        .registration_order = order;
    sessions
        .sessions
        .get_mut(&1)
        .unwrap()
        .selected_tracees
        .get_mut(&tracee)
        .unwrap()
        .0 |= crate::flags::TRACE_SEND;
    assert!(
        sessions
            .prepare_selected_link_trace_source_clear(&tracee, &inheritance)
            .is_ok()
    );
    let flags = sessions.commit_selected_link_trace_source(&tracee, &inheritance);
    assert_eq!(
        flags,
        crate::flags::TRACE_CALLS | crate::flags::TRACE_PROCS | crate::flags::TRACE_SEND
    );
    assert_eq!(sessions.publication_revision, before_revision + 1);
    let second = sessions
        .prepare_selected_link_trace_source(&tracee)
        .unwrap();
    assert!(second.changes.is_empty());
    assert!(
        sessions
            .prepare_selected_link_trace_source_clear(&tracee, &second)
            .is_ok()
    );
    assert_eq!(
        sessions.commit_selected_link_trace_source(&tracee, &second),
        flags
    );
    assert_eq!(sessions.publication_revision, before_revision + 1);
}

fn message_fixture(
    case: &str,
    count: usize,
    eligible: usize,
) -> (SessionMap, ErlPid, Vec<Arc<SelectedTraceSessionHandle>>) {
    assert!(eligible <= count);
    let (mut sessions, tracee, _key, handles) = if count == 0 {
        (
            SessionMap::default(),
            pid(1),
            MfaKey {
                module: "m".into(),
                function: "f".into(),
                arity: 1,
            },
            Vec::new(),
        )
    } else {
        call_fixture("empty", count, 8)
    };
    let dead = {
        let identity = SelectedTraceSessionIdentity {
            id: 100000,
            name: Atom::known("expired"),
            weak_id: 100000,
        };
        let reference = Ref::external(
            erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[100000]).unwrap(),
        );
        let handle = SelectedTraceSessionHandle::new(
            identity,
            reference,
            SelectedSessionTracer::Pid(pid(2)),
            |_| {},
        );
        Arc::downgrade(&handle)
    };
    for (&id, row) in &mut sessions.sessions {
        let (flags, association, _) = row.selected_tracees.get_mut(&tracee).unwrap();
        *flags = if usize::try_from(id).unwrap() < eligible {
            crate::flags::TRACE_SEND | crate::flags::TRACE_RECEIVE
        } else {
            crate::flags::TRACE_PROCS
        };
        row.send_tracing.on = case != "off";
        row.recv_tracing.on = case != "off";
        match case {
            "normal" | "off" | "absent" => {}
            "self" => {
                *association = SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(
                    tracee.clone(),
                ))
            }
            "expired" => *association = SelectedTraceeAssociation::Session(dead.clone()),
            "module" => {
                *association = SelectedTraceeAssociation::Direct(SelectedTraceDestination::Module {
                    module: Atom::known("perf_tracer"),
                    state: OwnedTerm::portable_atom(Atom::known("retained_state")),
                })
            }
            _ => panic!("unknown message workload {case}"),
        }
        if case == "absent" {
            row.selected_tracees.remove(&tracee);
        }
    }
    (sessions, tracee, handles)
}

fn message_snapshot(
    sessions: &SessionMap,
    tracee: &ErlPid,
    class: SelectedMessageTraceClass,
) -> Result<Vec<SelectedMessageTraceRoute>, std::collections::TryReserveError> {
    sessions.selected_message_routes(tracee, class)
}

fn check_messages(
    sessions: &SessionMap,
    tracee: &ErlPid,
    class: SelectedMessageTraceClass,
    case: &str,
    eligible: usize,
) -> usize {
    let routes = message_snapshot(sessions, tracee, class).unwrap();
    let expected = if matches!(case, "off" | "absent" | "self" | "expired") {
        0
    } else {
        eligible
    };
    assert_eq!(routes.len(), expected);
    println!(
        "retained_route_capacity_bytes={}",
        routes.capacity() * core::mem::size_of::<SelectedMessageTraceRoute>()
    );
    for (index, route) in routes.iter().enumerate() {
        assert_eq!(
            route.session_id,
            if index == 0 {
                0
            } else {
                u64::try_from(eligible - index).unwrap()
            }
        );
        assert_eq!(
            route.flags,
            crate::flags::TRACE_SEND | crate::flags::TRACE_RECEIVE
        );
        assert!(route.program.is_none());
        match &route.destination {
            SelectedTraceDestination::Process(destination) => assert_eq!(destination, &pid(2)),
            SelectedTraceDestination::Module { module, state } => {
                assert_eq!(case, "module");
                assert_eq!(module.as_str(), "perf_tracer");
                assert_eq!(state.as_portable_atom().unwrap().as_str(), "retained_state");
            }
            SelectedTraceDestination::Port(_) => panic!("this fixture selects no port"),
        }
    }
    expected
}

#[test]
fn message_routes_preserve_eligibility_order_and_suppressed_destinations() {
    for class in [
        SelectedMessageTraceClass::Send,
        SelectedMessageTraceClass::Receive,
    ] {
        for case in ["normal", "off", "absent", "self", "expired", "module"] {
            for eligible in [0, 1, 8] {
                let (sessions, tracee, _handles) = message_fixture(case, 8, eligible);
                check_messages(&sessions, &tracee, class, case, eligible);
            }
        }
    }
}

#[test]
#[ignore = "fixed-work selected message route comparison"]
fn message_routes_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "normal".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(8, |v| v.parse::<usize>().unwrap());
    let eligible = std::env::var("DREAM_TRACE_ELIGIBLE").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let class = if std::env::var("DREAM_TRACE_CLASS").as_deref() == Ok("receive") {
        SelectedMessageTraceClass::Receive
    } else {
        SelectedMessageTraceClass::Send
    };
    let (sessions, tracee, _handles) = message_fixture(&case, count, eligible);
    let expected = check_messages(&sessions, &tracee, class, &case, eligible);
    let mut digest = 0;
    for _ in 0..iterations {
        let routes = message_snapshot(&sessions, &tracee, class).unwrap();
        digest += routes.len();
        drop(std::hint::black_box(routes));
    }
    assert_eq!(digest, iterations * expected);
    println!(
        "case={case} sessions={count} eligible={eligible} iterations={iterations} work_digest={digest}"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "shared-registry message reader comparison"]
fn message_routes_threaded_fixed_work() {
    let case = std::env::var("DREAM_TRACE_CASE").unwrap_or_else(|_| "normal".into());
    let count = std::env::var("DREAM_TRACE_SESSIONS").map_or(64, |v| v.parse::<usize>().unwrap());
    let eligible = std::env::var("DREAM_TRACE_ELIGIBLE").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TRACE_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let (sessions, tracee, _handles) = message_fixture(&case, count, eligible);
    let expected = check_messages(
        &sessions,
        &tracee,
        SelectedMessageTraceClass::Send,
        &case,
        eligible,
    );
    let sessions = std::sync::RwLock::new(sessions);
    let ready = std::sync::Barrier::new(2);
    let digest = std::thread::scope(|threads| {
        let workers = (0..2)
            .map(|worker| {
                let sessions = &sessions;
                let tracee = &tracee;
                let ready = &ready;
                threads.spawn(move || {
                    let task = std::fs::read_link("/proc/thread-self").unwrap();
                    let affinity = std::process::Command::new("taskset")
                        .args(["-pc", &(2 + worker).to_string()])
                        .arg(task.file_name().unwrap())
                        .output()
                        .unwrap();
                    assert!(affinity.status.success(), "{affinity:?}");
                    ready.wait();
                    let mut digest = 0;
                    for _ in 0..iterations {
                        let routes = message_snapshot(
                            &sessions.read().unwrap(),
                            tracee,
                            SelectedMessageTraceClass::Send,
                        )
                        .unwrap();
                        digest += routes.len();
                        drop(std::hint::black_box(routes));
                    }
                    digest
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(digest, 2 * iterations * expected);
    println!(
        "case={case} workers=2 sessions={count} eligible={eligible} iterations={iterations} work_digest={digest}"
    );
}
