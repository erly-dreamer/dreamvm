use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, charlist, mock_rpc, ok_reply, proper_list,
};
use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::cover::blocking::{
    AnchorPolicy, CoverClientError, CoverConfig, CoverPath, CoverSession, CoverageMode,
    ModuleFilter,
};
use erly_symbols::{Atom, Pid};

/// Extract the `Err` from a `Result` without requiring `T: Debug`.
fn expect_err<T>(result: Result<T, CoverClientError>, msg: &str) -> CoverClientError {
    match result {
        Err(e) => e,
        Ok(_) => panic!("{msg}: expected Err but got Ok"),
    }
}

const TIMEOUT: Duration = Duration::from_millis(200);

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(a("target@127.0.0.1"), 77, 0, 1)
}

fn extract_mf(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    let Term::Atom(m) = &request[1] else {
        panic!("M should be an atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F should be an atom");
    };
    (m.as_str().to_owned(), f.as_str().to_owned())
}

/// Extract the RPC argument list from a `RegSend` envelope: the request
/// tuple is `{call, M, F, Args, ...}`.
fn extract_args(msg: &DistMessage) -> Vec<Term> {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    assert!(request.len() >= 4, "request should carry an args element");
    match &request[3] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil), "args must be proper");
            elements.clone()
        }
        Term::Nil => vec![],
        other => panic!("expected args list, got {other:?}"),
    }
}

/// Per F-0006 (probe-first): scripts the "companion already loaded"
/// branch: 3 anchor RPCs (system_info -> version -> install_anchor).
fn anchor_install_replies(pid: &Pid) -> Vec<Term> {
    vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
    ]
}

fn complete_native_begin_after_anchor(pid: &Pid, module_list: Vec<Term>) -> Vec<Term> {
    let mut v = Vec::new();
    v.push(atom_term("true")); // coverage_support
    v.extend(anchor_install_replies(pid)); // 3 anchor RPCs (probe-first)
    v.push(proper_list(module_list)); // erlang:loaded
    v.push(atom_term("none")); // set_coverage_mode
    v.push(atom_term("ok")); // update_anchor
    v
}

// ---------------------------------------------------------------------------
// CoverNotAvailable: coverage_support/0 = false with explicit Native path
// ---------------------------------------------------------------------------

#[test]
fn cover_not_available_when_coverage_support_is_false() {
    // Consumer explicitly requests CoverPath::Native; peer replies false.
    let replies = vec![
        atom_term("false"), // code:coverage_support/0 -> false
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(err, CoverClientError::CoverNotAvailable { .. }),
        "expected CoverNotAvailable, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// CoverModeUnsupported: mode = Branch, path = Native (always unsupported)
// ---------------------------------------------------------------------------

#[test]
fn cover_mode_unsupported_branch_on_native_path() {
    // Branch requires form-patch; explicit Native path with Branch mode.
    let replies = vec![
        atom_term("true"), // coverage_support/0 -> true (path is viable for other modes)
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Branch,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(
            err,
            CoverClientError::CoverModeUnsupported {
                mode: CoverageMode::Branch,
                path: CoverPath::Native,
            }
        ),
        "expected CoverModeUnsupported(Branch/Native), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Adapter: adapter-level send failure
// ---------------------------------------------------------------------------

#[test]
fn adapter_error_surfaces_on_send_failure() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(err, CoverClientError::Adapter { .. }),
        "expected Adapter error, got {err:?}"
    );
    // The rejected send's correlation must be retired: the caller-owned
    // `Rpc` holds no awaiting pending entry after the error.
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "a rejected send must cancel its registration"
    );
}

// ---------------------------------------------------------------------------
// UnexpectedReply: wrong shape for coverage_support/0
// ---------------------------------------------------------------------------

#[test]
fn unexpected_reply_on_coverage_support_wrong_shape() {
    // coverage_support/0 returns a non-boolean integer -- unexpected shape.
    let replies = vec![
        Term::Integer(42), // wrong: should be 'true' or 'false'
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(
            err,
            CoverClientError::UnexpectedReply {
                context: "code:coverage_support/0",
                ..
            }
        ),
        "expected UnexpectedReply for coverage_support/0, got {err:?}"
    );
}

#[test]
fn unexpected_reply_on_get_coverage_wrong_shape() {
    let pid = make_pid();
    let mut replies = complete_native_begin_after_anchor(&pid, vec![atom_term("mymod")]);
    // snapshot: reply with wrong shape (integer instead of {ok, list})
    replies.push(Term::Integer(99));

    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let result = session.snapshot(TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(err, CoverClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply on malformed get_coverage reply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NotCovered: get_coverage/2 returns {badrpc, {'EXIT', {badarg, _}}} or {error, _}
// (module loaded before set_coverage_mode -- best-effort skip in survey)
// ---------------------------------------------------------------------------

#[test]
fn not_covered_badrpc_exit_badarg_skipped_in_survey() {
    // Over rpc:call (rex path), a remote badarg from get_coverage/2 surfaces
    // as {badrpc, {'EXIT', {badarg, []}}}. This is the REAL rex shape --
    // not the bare {'EXIT', {badarg, _}} -- which only arises on direct-call
    // paths. The survey skips NotCovered modules; snapshot succeeds with empty
    // module list.
    let pid = make_pid();
    let mut replies = complete_native_begin_after_anchor(&pid, vec![atom_term("mymod")]);
    // snapshot reply: {badrpc, {'EXIT', {badarg, []}}}
    let exit_badarg = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
    ]);
    replies.push(Term::Tuple(vec![atom_term("badrpc"), exit_badarg]));

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let snap = session
        .snapshot(TIMEOUT)
        .expect("snapshot should succeed (NotCovered is skipped)");
    assert!(
        snap.modules.is_empty(),
        "skipped NotCovered module; expected empty modules, got {:?}",
        snap.modules
    );
    // The empty snapshot is only meaningful if the selected module's
    // coverage request was issued (and its reply consumed by the skip).
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        8,
        "7 begin RPCs + 1 get_coverage expected, got {}",
        msgs.len()
    );
    let (m, f) = extract_mf(&msgs[7]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "get_coverage"));
    assert_eq!(
        extract_args(&msgs[7]),
        vec![Term::Atom(a("function")), Term::Atom(a("mymod"))],
        "the coverage request targets the selected module at function level"
    );
}

#[test]
fn not_covered_direct_exit_badarg_skipped_in_survey() {
    // Direct-call path (not via rpc:call): {'EXIT', {badarg, []}} can also
    // appear. Preserved for completeness; not the primary rex shape.
    let pid = make_pid();
    let mut replies = complete_native_begin_after_anchor(&pid, vec![atom_term("mymod")]);
    // snapshot reply: {'EXIT', {badarg, []}}
    replies.push(Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
    ]));

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let snap = session
        .snapshot(TIMEOUT)
        .expect("snapshot should succeed (NotCovered is skipped)");
    assert!(
        snap.modules.is_empty(),
        "skipped NotCovered module; expected empty modules, got {:?}",
        snap.modules
    );
    // The empty snapshot is only meaningful if the selected module's
    // coverage request was issued (and its reply consumed by the skip).
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        8,
        "7 begin RPCs + 1 get_coverage expected, got {}",
        msgs.len()
    );
    let (m, f) = extract_mf(&msgs[7]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "get_coverage"));
    assert_eq!(
        extract_args(&msgs[7]),
        vec![Term::Atom(a("function")), Term::Atom(a("mymod"))],
        "the coverage request targets the selected module at function level"
    );
}

#[test]
fn error_tuple_reply_on_get_coverage_is_unexpected_reply() {
    // `code:get_coverage/2` never produces `{error, Reason}`. The NIF raises
    // `badarg`, which surfaces as `{badrpc, {'EXIT', {badarg, _}}}` over
    // `rpc:call`. An `{error, _}` shape is therefore `UnexpectedReply`, not
    // `NotCovered`.
    let pid = make_pid();
    let mut replies = complete_native_begin_after_anchor(&pid, vec![atom_term("mymod")]);
    replies.push(Term::Tuple(vec![
        atom_term("error"),
        atom_term("not_supported"),
    ]));

    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let err = session.snapshot(TIMEOUT).unwrap_err();
    assert!(
        matches!(err, CoverClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for {{error, _}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// AnchorRequired: RequireAnchor + companion absent (version mismatch)
// ---------------------------------------------------------------------------

#[test]
fn anchor_required_when_companion_absent() {
    // Simulate companion absent: version/0 returns wrong version number
    // on the FIRST probe (per F-0006 probe-first ordering).
    // erly-anchor surfaces AnchorError::Companion on version mismatch,
    // which maps to CoverClientError::AnchorRequired.
    let replies = vec![
        atom_term("true"), // coverage_support -> true (comes first)
        charlist("27"),    // system_info
        // Wrong version (no load_binary in the probe-first flow when the
        // peer responds with an integer, even a too-low one).
        Term::SmallInteger(0),
    ];

    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        matches!(err, CoverClientError::AnchorRequired { .. }),
        "expected AnchorRequired on companion version mismatch, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// FormPatch path is now operational (chunk B). These tests verify the path
// proceeds past path-resolution and into the instrument pipeline, requiring
// more replies than the old "return FormPatchDeferred immediately" shape.
// ---------------------------------------------------------------------------

/// Explicit FormPatch + Function mode resolves the path successfully, then
/// attempts to query `erlang:loaded/0`. Verify the path is no longer
/// `FormPatchDeferred` by checking the error is something downstream (a
/// transport/timeout error when the mock has no `loaded` reply).
#[test]
fn form_patch_explicit_path_proceeds_past_path_resolution() {
    let replies = vec![];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        !matches!(err, CoverClientError::FormPatchDeferred { .. }),
        "FormPatch path must NOT return FormPatchDeferred (chunk B implemented): {err:?}"
    );
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1, "expected only erlang:loaded/0");
    let (module, function) = extract_mf(&msgs[0]);
    assert_eq!(module, "erlang");
    assert_eq!(function, "loaded");
}

/// Auto + Branch mode resolves to FormPatch (not deferred). Verify the path
/// proceeds past path-resolution into the instrument pipeline: the recorded
/// requests are the coverage-support probe followed by the loaded-module
/// query, and the surfaced error is that query's timeout.
#[test]
fn form_patch_auto_branch_proceeds_past_path_resolution() {
    // Only coverage_support reply; erlang:loaded/0 will time out -> not FormPatchDeferred.
    let replies = vec![
        atom_term("true"), // coverage_support
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Auto,
        mode: CoverageMode::Branch,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("mymod")]),
        companion_required_for_form_patch: true,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let err = expect_err(result, "expected Err");
    assert!(
        !matches!(err, CoverClientError::FormPatchDeferred { .. }),
        "Auto+Branch must NOT return FormPatchDeferred (chunk B implemented): {err:?}"
    );
    assert!(
        matches!(
            err,
            CoverClientError::Timeout {
                context: "erlang:loaded/0"
            }
        ),
        "expected the loaded-module query to time out, got {err:?}"
    );
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        2,
        "expected coverage_support then erlang:loaded/0, got {}",
        msgs.len()
    );
    let (m0, f0) = extract_mf(&msgs[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("code", "coverage_support"));
    let (m1, f1) = extract_mf(&msgs[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("erlang", "loaded"));
}

// ---------------------------------------------------------------------------
// Cluster variant: Cluster error surfaces as Cluster(String)
// ---------------------------------------------------------------------------

#[test]
fn cluster_error_variant_is_constructible() {
    // The Cluster variant is only produced by the ClusterCoverSession fan-out
    // path; we verify it is constructible and Display-serialises correctly
    // without needing a full cluster setup.
    let err = CoverClientError::Cluster {
        source: Box::from("peer node down"),
    };
    let s = err.to_string();
    assert!(s.contains("cluster session error"), "{s}");
    assert!(s.contains("peer node down"), "{s}");
}

// ---------------------------------------------------------------------------
// SpawnNotNegotiated: surfaced from erly-rpc
// ---------------------------------------------------------------------------

#[test]
fn spawn_not_negotiated_variant_is_constructible() {
    // SpawnNotNegotiated wraps erly_dist::rpc::SpawnNotNegotiated.
    // Verify the error chain round-trips without panicking.
    let inner = erly_dist::rpc::SpawnNotNegotiated;
    let err = CoverClientError::SpawnNotNegotiated(inner);
    let s = err.to_string();
    assert!(s.contains("spawn flag not negotiated"), "{s}");
}

// ---------------------------------------------------------------------------
// AlreadyCovered variant
// ---------------------------------------------------------------------------

#[test]
fn already_covered_variant_display() {
    let err = CoverClientError::AlreadyCovered {
        module: a("hot_module"),
    };
    let s = err.to_string();
    assert!(s.contains("hot_module"), "{s}");
    assert!(s.contains("already covered"), "{s}");
}
