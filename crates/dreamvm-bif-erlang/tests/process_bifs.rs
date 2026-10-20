//! Real BEAM evidence for process BIF results, VM-local identities, timer
//! delivery, monitor flushing, and completed group-leader I/O requests.
//! The fixture retains local PID/reference comparisons inside BEAM and exposes
//! exact owned ETF results through the selected runtime harness.

use dreamvm_bif_erlang::ProcessBifTable;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// Real selected-runtime replacements retain local identities inside BEAM.
fn selected_case(function: &str, case: &str) -> dreamvm_test_harness::CallResult {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("process_bifs_selected")
        .expect("committed process fixture");
    if function == "io_case" {
        for module in ["otp/io", "otp/unicode", "otp/io_lib"] {
            harness
                .load_fixture(module)
                .expect("committed OTP I/O wrapper");
        }
    }
    let result = harness.call(
        "process_bifs_selected",
        function,
        &[erly_etf::Term::Atom(
            erly_symbols::Atom::from_utf8(case.as_bytes()).unwrap(),
        )],
    );
    if function == "display" && result.result.is_err() {
        let exception = result.expect_exception();
        let (class, _, reason, stack) = exception.into_parts();
        panic!(
            "display({case}) raised {class:?}: reason={:?}, stack={:?}",
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            dreamvm_etf::owned_to_etf(stack).unwrap(),
        );
    }
    result
}
fn selected_badarg(function: &str, case: &str) {
    let exception = selected_case(function, case).expect_exception();
    let (class, _, reason, _) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        erly_etf::Term::Atom(erly_symbols::Atom::known("badarg"))
    );
}
fn selected_true(function: &str, case: &str) {
    selected_case(function, case)
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("true")));
}

// ---------------------------------------------------------------------------
// erlang:group_leader/0
// ---------------------------------------------------------------------------

#[test]
fn group_leader_0_returns_self_when_unset() {
    selected_true("group", "unset");
}

#[test]
fn group_leader_0_returns_set_leader() {
    selected_true("group", "set");
}

// ---------------------------------------------------------------------------
// erlang:group_leader/2
// ---------------------------------------------------------------------------

#[test]
fn group_leader_2_returns_true_on_success() {
    selected_true("group", "success");
}

#[test]
fn group_leader_2_accepts_external_leader_for_local_target() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness.load_fixture("process_bifs_selected").unwrap();
    let leader = erly_etf::Term::Pid(erly_symbols::Pid::new(
        "rpc_client@127.0.0.1".parse().unwrap(),
        7,
        0,
        1,
    ));
    harness
        .call(
            "process_bifs_selected",
            "external_group",
            std::slice::from_ref(&leader),
        )
        .expect_value(leader);
}

#[test]
fn group_leader_2_raises_badarg_for_non_pid_leader() {
    selected_badarg("group", "non_pid_leader");
}

#[test]
fn group_leader_2_raises_badarg_for_non_pid_target() {
    selected_badarg("group", "non_pid_target");
}

#[test]
fn group_leader_2_raises_badarg_for_dead_target() {
    selected_badarg("group", "dead_target");
}

// ---------------------------------------------------------------------------
// erlang:garbage_collect/0
// ---------------------------------------------------------------------------

#[test]
fn garbage_collect_0_returns_true() {
    selected_true("gc", "return");
}

#[test]
fn garbage_collect_1_is_left_to_the_otp_erlang_wrapper() {
    let table = ProcessBifTable::new();
    assert!(
        table.lookup("erlang", "garbage_collect", 1).is_none(),
        "OTP implements erlang:garbage_collect/1 as an Erlang wrapper over /2"
    );
}

#[test]
fn garbage_collect_0_arms_gc_request() {
    selected_true("gc", "collection");
}

// ---------------------------------------------------------------------------
// process_info: initial_call
// ---------------------------------------------------------------------------

#[test]
fn process_info_initial_call_returns_mfa_when_set() {
    selected_case("info", "initial_call").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("initial_call")),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("process_bifs_selected")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("info")),
            erly_etf::Term::SmallInteger(1),
        ]),
    ]));
}

// ---------------------------------------------------------------------------
// process_info: monitored_by
// ---------------------------------------------------------------------------

#[test]
fn process_info_monitored_by_returns_empty_list_when_none() {
    selected_case("info", "monitored_by").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("monitored_by")),
        erly_etf::Term::Nil,
    ]));
}

// ---------------------------------------------------------------------------
// process_info: backtrace + last_calls stubs
// ---------------------------------------------------------------------------

#[test]
fn process_info_backtrace_returns_tuple_with_binary() {
    let value = dreamvm_etf::owned_to_etf(selected_case("info", "backtrace").expect_ok()).unwrap();
    assert!(
        matches!(&value, erly_etf::Term::Tuple(parts)
        if parts.len() == 2 && matches!(&parts[0], erly_etf::Term::Atom(atom) if atom.as_str() == "backtrace")
        && matches!(&parts[1], erly_etf::Term::Binary(_))),
        "backtrace tuple: {value:?}"
    );
}

#[test]
fn process_info_last_calls_returns_false_stub() {
    selected_case("info", "last_calls").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("last_calls")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
    ]));
}

#[test]
fn process_info_binary_returns_empty_list_when_none() {
    selected_case("info", "binary").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("binary")),
        erly_etf::Term::Nil,
    ]));
}

// ---------------------------------------------------------------------------
// erts_internal:flush_monitor_messages/3  (task #124)
// ---------------------------------------------------------------------------

/// flush_monitor_messages with a matching DOWN in the mailbox returns Reply
/// and drains the message.
#[test]
fn flush_monitor_messages_drains_matching_down_and_returns_reply() {
    selected_case("flush", "single").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]));
}

/// flush_monitor_messages on an empty mailbox returns Reply.
#[test]
fn flush_monitor_messages_on_empty_mailbox_returns_reply() {
    selected_case("flush", "empty").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]));
}

/// flush_monitor_messages with Multi=true drains all matching messages,
/// leaving unrelated messages intact.
#[test]
fn flush_monitor_messages_multi_true_drains_all_matching() {
    selected_case("flush", "multi").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]));
}

// ---------------------------------------------------------------------------
// erts_internal:process_display/2
//
// Backs `erlang:process_display/2`. Writes the target process's stack
// backtrace to stderr and returns `true`. The BIF returns the bare atoms
// `badopt` / `badarg` (the Erlang wrapper converts `badopt` to a `badarg`
// raise) rather than raising directly, so these tests assert on the returned
// atom -- the same convention as the other erts_internal helpers.
//
// OTP: `erts/emulator/beam/erl_bif_info.c` `erts_internal_process_display_2`.
// ---------------------------------------------------------------------------

#[test]
fn process_display_waiting_peer_backtrace_returns_true() {
    selected_true("display", "peer");
}

#[test]
fn process_display_self_backtrace_returns_true() {
    selected_case("display", "self")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("true")));
}

#[test]
fn process_display_unknown_type_returns_badopt() {
    selected_case("display", "unknown_type")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("badopt")));
}

#[test]
fn process_display_dead_pid_returns_badarg() {
    selected_case("display", "dead_pid")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("badarg")));
}

#[test]
fn process_display_non_pid_returns_badarg() {
    selected_case("display", "non_pid")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("badarg")));
}

// ---------------------------------------------------------------------------
// erlang:start_timer/send_after -- the OTP upper time-bound (ERTS_MONOTONIC_END)
//
// OTP 29.0.5 rejects a relative `Time` (or an absolute deadline) that would
// place the timer past `ERTS_MONOTONIC_END` with `error:badarg`
// (`fvalue = am_time`), NOT a silently-saturated never-firing timer. Verified
// against the mise-pinned OTP: `erlang:system_info(end_time)` converted to
// milliseconds is 8_646_911_283_000, and
//   erlang:start_timer(8_646_911_283_001, self(), x, [{abs,true}])  -> badarg
//   erlang:start_timer(8_646_911_283_000, self(), x, [{abs,true}])  -> ref
// For the relative form OTP checks `now + Time` against the same end, so a
// relative `Time` well past the end span raises while ordinary delays succeed.
//
// OTP source: `erl_hl_timer.c::parse_timeout_pos` (the
// `t > ERTS_MONOTONIC_TO_MSEC(ERTS_MONOTONIC_END) -> return 1` arm, which the
// BIFs turn into `BADARG` with `fvalue = am_time`).
// ---------------------------------------------------------------------------

#[test]
fn start_timer_3_over_monotonic_end_raises_badarg() {
    selected_badarg("timer", "start_relative_over_end");
}

#[test]
fn send_after_3_over_monotonic_end_raises_badarg() {
    selected_badarg("timer", "send_relative_over_end");
}

#[test]
fn start_timer_4_abs_over_monotonic_end_raises_badarg() {
    selected_badarg("timer", "start_absolute_over_end");
}

#[test]
fn send_after_4_abs_over_monotonic_end_raises_badarg() {
    selected_badarg("timer", "send_absolute_over_end");
}

#[test]
fn start_timer_4_abs_at_monotonic_end_succeeds() {
    selected_case("timer", "at_end").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]));
}

#[test]
fn start_timer_3_small_time_still_succeeds() {
    selected_true("timer", "short");
}

// ---------------------------------------------------------------------------
// Timer BIF contract battery (differential vs OTP 29.0.5)
//
// These assert the OBSERVABLE CONTRACTS -- message SHAPES, return-value forms,
// cancel/read remaining-ms-or-false, and the `{abs, true}` option -- never an
// exact elapsed time. Real BEAM receive completion observes the ordinary timer
// delivery path, retaining reference identity comparisons inside the fixture.
// ---------------------------------------------------------------------------

/// OTP: `erlang:start_timer(T, Self, Msg)` delivers `{timeout, Ref, Msg}` --
/// the wrapped shape -- where `Ref` is the ref the BIF returned. Verified:
///   start_timer delivered: {timeout,#Ref<...>,hello}
#[test]
fn start_timer_delivers_wrapped_timeout_tuple() {
    selected_true("timer", "wrapped");
}

/// OTP: `erlang:send_after(T, Self, Msg)` delivers the BARE `Msg` -- no
/// `{timeout, ...}` wrapper. Verified:
///   send_after delivered: bare_msg
#[test]
fn send_after_delivers_bare_message() {
    selected_true("timer", "bare");
}

/// OTP `cancel_timer/1` on a LIVE timer returns the remaining ms (a
/// non-negative integer <= the original delay); a second cancel returns
/// `false`. Verified:
///   cancel active integer? true inrange true
///   cancel already-cancelled -> false
#[test]
fn cancel_timer_returns_remaining_ms_then_false() {
    selected_case("timer", "cancel_twice").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
    ]));
}

/// OTP `read_timer/1` is a non-destructive peek: returns remaining ms on a
/// live timer, then `false` after the timer is cancelled. Verified:
///   read active integer? true
///   read after cancel -> false
#[test]
fn read_timer_peeks_remaining_then_false_after_cancel() {
    selected_case("timer", "read_then_cancel").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
    ]));
}

/// OTP: `cancel_timer` / `read_timer` on a ref that names no timer (a fresh
/// `make_ref()` that was never a timer) returns `false`. Verified:
///   cancel fake ref -> false
///   read fake ref -> false
#[test]
fn cancel_and_read_unknown_ref_return_false() {
    selected_case("timer", "unknown_ref").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
    ]));
}

/// OTP `cancel_timer(Ref, [{async, true}, {info, true}])`: returns `ok`
/// synchronously AND delivers a `{cancel_timer, Ref, Result}` info message to
/// the caller. Verified:
///   cancel async+info sync-return -> ok
///   cancel async info msg: {cancel_timer,#Ref<...>,10000} (tuple_size 3)
#[test]
fn cancel_timer_async_info_returns_ok_and_delivers_info_message() {
    selected_case("timer", "async_info").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
    ]));
}

/// OTP `cancel_timer(Ref, [{async, true}, {info, false}])`: returns `ok`
/// synchronously and delivers NO message. Verified:
///   cancel async+noinfo -> ok
///   async noinfo no message (correct)
#[test]
fn cancel_timer_async_no_info_returns_ok_with_no_message() {
    selected_case("timer", "async_no_info")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("ok")));
}

/// OTP `cancel_timer(Ref, [{info, false}])` (synchronous): returns `ok`, no
/// remaining-ms value. Verified:
///   cancel sync+info=false -> ok
#[test]
fn cancel_timer_sync_no_info_returns_ok() {
    selected_case("timer", "sync_no_info")
        .expect_value(erly_etf::Term::Atom(erly_symbols::Atom::known("ok")));
}

/// OTP: a malformed option list (`{info, notbool}`, an improper list, or an
/// unknown option) raises `badarg`. Verified:
///   cancel bad opt {info,notbool} -> {error,badarg}
///   cancel unknown opt -> {error,badarg}
#[test]
fn cancel_timer_bad_options_raise_badarg() {
    for case in [
        "cancel_bad_value",
        "cancel_unknown_option",
        "cancel_improper_options",
    ] {
        selected_badarg("timer", case);
    }
}

/// OTP: `start_timer/4` with `{abs, true}` arms an ABSOLUTE monotonic
/// deadline. Because DREAM's `dreamvm_timer::now_ms` and `erlang:monotonic_time`
/// now share ONE epoch, a deadline computed from `monotonic_time(millisecond)`
/// expires correctly against the wheel's sweep. A near-future absolute deadline
/// fires `{timeout, Ref, Msg}`. Verified:
///   abs future delivered: {timeout,#Ref<...>,abs_hi}
#[test]
fn start_timer_abs_true_future_deadline_fires() {
    selected_true("timer", "abs_future");
}

/// An absolute deadline before the current external monotonic time delivers
/// the bare send_after payload without waiting for a future deadline.
#[test]
fn send_after_abs_true_past_deadline_fires_immediately() {
    selected_true("timer", "abs_past");
}

/// Absolute zero remains a valid external deadline, even when it is future.
#[test]
fn send_after_abs_true_zero_deadline_returns_reference() {
    selected_true("timer", "abs_zero");
}

/// Absolute deadlines use OTP's external monotonic epoch. Negative -1 is
/// valid in the pinned runtime and must not be rejected as a relative delay.
#[test]
fn start_timer_abs_true_negative_deadline_returns_reference() {
    selected_true("timer", "negative_absolute_start");
    selected_true("timer", "negative_absolute_send");
}

/// OTP: `send_after(0, Self, Msg)` (relative, zero delay) is valid and fires
/// the bare Msg on the next sweep. Verified:
///   zero-delay: zero
#[test]
fn send_after_zero_relative_delay_fires() {
    selected_true("timer", "relative_zero");
}

/// OTP: a negative relative `Time` raises `badarg`. Verified:
///   start_timer neg -> {'EXIT', {badarg, ...}}
#[test]
fn start_timer_negative_relative_time_raises_badarg() {
    selected_badarg("timer", "negative_relative");
}

/// OTP: `start_timer/4` with an unknown option raises `badarg`. Verified:
///   start_timer unknown opt -> {'EXIT', {badarg, ...}}
#[test]
fn start_timer_unknown_option_raises_badarg() {
    selected_badarg("timer", "unknown_start_option");
}

/// OTP: `cancel_timer/1` on a non-ref argument raises `badarg`. Verified:
///   cancel_timer non-ref -> {'EXIT', {badarg, ...}}
#[test]
fn cancel_timer_non_ref_raises_badarg() {
    selected_badarg("timer", "cancel_non_ref");
}

/// `start_timer` resolves a REGISTERED-NAME dest at FIRE time (OTP defers
/// `erts_whereis_name_to_id` to expiry). Arm to a name registered AFTER the
/// timer is set; it still delivers. This pins the wheel's "store the atom, do
/// not resolve at arm time" contract.
#[test]
fn start_timer_to_registered_name_resolves_at_fire_time() {
    selected_true("timer", "late_name");
}

// ---------------------------------------------------------------------------
// io:put_chars/1 -- routes through the caller's custom group leader
// ---------------------------------------------------------------------------

/// `io:put_chars/1` writes to the calling process's group leader. When the GL
/// is a custom (non-self) process -- as every eunit test process installs --
/// the write must be delivered as `{io_request, Caller, ReplyAs, {put_chars,
/// unicode, Binary}}` to that GL, NOT printed to host stdout.
///
/// Pre-fix, `io:put_chars/1` always wrote to host stdout and delivered no
/// io_request, so eunit captured `[]` where OTP captures `[<<>>]` and leaked a
/// spurious empty `Output:` line into rebar3's eunit failure reports. The
/// payload is always a binary (a charlist or empty iolist is encoded), matching
/// OTP `io_request(Pid, {put_chars,Enc,Chars}) -> {put_chars, Enc, Binary}`.
#[test]
fn io_put_chars_1_routes_to_custom_group_leader_as_binary() {
    selected_case("io_case", "chars").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("put_chars")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("unicode")),
            erly_etf::Term::Binary(b"hi".to_vec()),
        ]),
    ]));
}

/// The empty-iolist case is the one eunit actually hits: a passing/failing test
/// with no output triggers `io:put_chars([])` from `eunit_proc:run_test/1`'s
/// output re-emit. OTP encodes `[]` to `<<>>`; that is what lets eunit's
/// `print_failure_output(_, [<<>>], _) -> ok` clause suppress the empty line.
#[test]
fn io_put_chars_1_empty_iolist_encodes_to_empty_binary() {
    selected_case("io_case", "empty").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("put_chars")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("unicode")),
            erly_etf::Term::Binary(vec![]),
        ]),
    ]));
}

/// `io:format(RegisteredName, Fmt, Args)` where `RegisteredName` names a live
/// local io_server (NOT the `standard_io` GL alias, nor the `standard_error` /
/// host fast-path atoms) must resolve the name via `whereis` and forward the
/// io_request to that process -- OTP `io.erl::request(Name) ->
/// request(whereis(Name))`. common_test's `ct_default_gl` is the motivating
/// consumer: under `rebar3 ct` it relays the io_request to a `file:open`
/// group leader, so `ct_framework`'s `ct_error_notify` separator block lands in
/// `ct.latest.log`, NOT on stdout.
///
/// Pre-fix, `classify_device` sent any non-special atom device to
/// `Device::Stdout`, so `io:format(ct_default_gl, ...)` wrote to host stdout and
/// delivered no io_request -- the extra separator block OTP suppresses leaked
/// onto `rebar3 ct` stdout (#175a). The write must be the function-form io_request
/// `{io_request, Caller, ReplyAs, {put_chars, unicode, io_lib, format, [Fmt, Args]}}`
/// with `Fmt`/`Args` forwarded UNEVALUATED (matching the explicit-pid device path).
#[test]
fn io_format_3_to_registered_io_server_forwards_io_request() {
    selected_case("io_case", "named").expect_value(erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("put_chars")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("unicode")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("io_lib")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("format")),
            erly_etf::Term::List {
                elements: vec![
                    erly_etf::Term::Binary(b"~ts~n".to_vec()),
                    erly_etf::Term::List {
                        elements: vec![erly_etf::Term::Binary(b"block".to_vec())],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                ],
                tail: Box::new(erly_etf::Term::Nil),
            },
        ]),
    ]));
}

/// The real OTP wrapper rejects an I/O request addressed to the caller itself.
#[test]
fn io_put_chars_1_self_group_leader_raises_calling_self() {
    let exception = selected_case("io_case", "self").expect_exception();
    let (class, _, reason, _) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        erly_etf::Term::Atom(erly_symbols::Atom::known("calling_self")),
    );
}
