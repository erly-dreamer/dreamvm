//! Pinned-OTP differential for the ADR 0045 process-convergence semantics.
//!
//! These are the R1 "freeze semantic fixtures" artifacts of
//! `docs/plans/rust-beam-process-convergence.md`. They pin, against real OTP
//! 29.0.5, what "the applied code runs as the applying process" MEANS:
//! identity, one ordered mailbox, one process-local state authority, one
//! exception edge, fun identity and higher-order provenance, and the
//! application-shaped yielding/receiving targets.
//!
//! They are deliberately pure BEAM. A native process's apply is routed
//! through a transient helper today (`spawn_apply_trampoline`), and the
//! Rust-side record of that CURRENT behaviour lives in
//! `crates/dreamvm-host-runtime/tests/convergence_current_behaviour.rs`. The
//! two halves are the mismatch the plan wants visible: this file is the
//! contract, that file is where DREAM stands against it.
//!
//! Every fixture returns relations, counts and normalised shapes rather than
//! pids, refs or stacktrace locations, so a DREAM/OTP comparison is a
//! comparison of semantics rather than of representation.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Marker prefix for the oracle's payload line.
///
/// An uncaught exception in a fixture's control child makes OTP's default
/// logger write a crash report, and under `-noshell` that report can share
/// the harness's output stream. Tagging the payload line means the oracle
/// reads its own result rather than whatever else the run printed.
const ORACLE_MARKER: &str = "DREAM-ORACLE-ETF:";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures")
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

/// Run `Module:run/0` (or `run/N` with the given literal argument source) on
/// the pinned OTP release and decode its `term_to_binary/1` result.
fn otp_oracle(call: &str) -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    // `require_canonical_beam` is what stops the "oracle" from silently being
    // DREAM's own `erl` shim resolved from PATH.
    otp.require_pinned_version()
        .expect("oracle must be the pinned OTP release");
    otp.require_canonical_beam()
        .expect("oracle must be canonical C BEAM, not a DREAM shim");
    let erl = otp.executable("erl").expect("pinned erl must exist");

    let eval = format!(
        "Bin = term_to_binary({call}), \
         io:format(\"~s~s~n\", [\"{ORACLE_MARKER}\", binary:encode_hex(Bin)]), \
         halt()."
    );
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        // Append, never prepend: a fixture must not shadow an OTP module.
        .arg("-pz")
        .arg(fixtures_dir())
        .arg("-eval")
        .arg(&eval)
        .output()
        .expect("run pinned OTP oracle");
    assert!(
        output.status.success(),
        "OTP oracle failed for {call}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(ORACLE_MARKER))
        .unwrap_or_else(|| panic!("OTP oracle emitted no marked ETF line for {call}:\n{stdout}"));
    erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP oracle ETF")
}

/// Run the same fixture inside DREAM.
///
/// The pinned OTP ebins are on the code path so callees the fixtures reach
/// (`lists`, `code`) lazy-load exactly as they do under `erl -pz`. The entry
/// module itself is still loaded explicitly: lazy load covers callees, not the
/// process's entry point.
fn dream_result(fixture: &str, function: &str) -> EtfTerm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut otp_ebins = otp.ebin_dirs().expect("pinned OTP code path must exist");
    // Match the oracle's appended fixture directory for fixture callees.
    otp_ebins.push(fixtures_dir());

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp_ebins));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(fixture))
        .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));
    selected_value::into_etf(
        vm.run_scheduled(fixture, function, &[])
            .unwrap_or_else(|error| panic!("{fixture}:{function} must complete on DREAM: {error}")),
    )
}

fn assert_matches_otp(fixture: &str, call: &str, note: &str) {
    assert_matches_otp_except(fixture, call, note, &[]);
}

/// Compare DREAM against the pinned-OTP oracle row by row.
///
/// Each fixture returns a tuple of `{Label, Value}` pairs, so a divergence
/// names itself. `recorded_divergences` lists the labels where DREAM is KNOWN
/// to differ today; each is registered in
/// `docs/reference/otp-parity-gaps.md`. Those rows are asserted to still
/// differ rather than skipped, so closing the gap fails this test and forces
/// the register row to be retired with the fix. Every other row must match
/// exactly.
fn assert_matches_otp_except(
    fixture: &str,
    call: &str,
    note: &str,
    recorded_divergences: &[(&str, &str)],
) {
    let expected = otp_oracle(call);
    let actual = dream_result(fixture, "run");
    if recorded_divergences.is_empty() {
        assert_eq!(
            actual, expected,
            "{fixture} diverged from pinned OTP 29.0.5.\n{note}\n--- OTP ---\n{expected:?}\n\
             --- DREAM ---\n{actual:?}"
        );
        return;
    }

    let expected_rows = labelled_rows(&expected, fixture, "OTP");
    let actual_rows = labelled_rows(&actual, fixture, "DREAM");
    assert_eq!(
        actual_rows.len(),
        expected_rows.len(),
        "{fixture} returned a different number of rows on DREAM ({}) than on \
         pinned OTP ({})",
        actual_rows.len(),
        expected_rows.len()
    );

    for ((actual_label, actual_value), (expected_label, expected_value)) in
        actual_rows.iter().zip(expected_rows.iter())
    {
        assert_eq!(
            actual_label, expected_label,
            "{fixture} row order diverged: DREAM {actual_label:?} vs OTP {expected_label:?}"
        );
        match recorded_divergences
            .iter()
            .find(|(label, _)| label == actual_label)
        {
            Some((_, register_note)) => assert_ne!(
                actual_value, expected_value,
                "{fixture} row {actual_label:?} now MATCHES pinned OTP. That is good \
                 news: retire its row from docs/reference/otp-parity-gaps.md and drop \
                 it from this test's recorded divergences.\nRegistered as: {register_note}"
            ),
            None => assert_eq!(
                actual_value, expected_value,
                "{fixture} row {actual_label:?} diverged from pinned OTP 29.0.5.\n{note}\n\
                 --- OTP ---\n{expected_value:?}\n--- DREAM ---\n{actual_value:?}"
            ),
        }
    }
}

/// Split a `{{Label, Value}, ...}` fixture result into its labelled rows.
fn labelled_rows(term: &EtfTerm, fixture: &str, side: &str) -> Vec<(String, EtfTerm)> {
    let EtfTerm::Tuple(rows) = term else {
        panic!("{fixture} ({side}) must return a tuple of labelled rows, got {term:?}")
    };
    rows.iter()
        .map(|row| {
            let EtfTerm::Tuple(pair) = row else {
                panic!("{fixture} ({side}) row must be a 2-tuple, got {row:?}")
            };
            assert_eq!(pair.len(), 2, "{fixture} ({side}) row must be a 2-tuple");
            let EtfTerm::Atom(label) = &pair[0] else {
                panic!("{fixture} ({side}) row label must be an atom, got {row:?}")
            };
            (label.as_str().to_owned(), pair[1].clone())
        })
        .collect()
}

/// Semantic evidence row: "Applying identity".
///
/// An apply, a local fun, an external fun, a nested higher-order call and a
/// fun RECEIVED from another process all execute as the calling process; a
/// spawn does not. The last two rows are what stop this from being satisfied
/// vacuously: `received_fun_runs_as_receiver` is the higher-order provenance
/// rule, and `separate_process_differs` is the control that a conforming
/// implementation cannot pass by collapsing every process into one.
#[test]
fn apply_identity_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_identity",
        "convergence_apply_identity:run()",
        "Every relation must be `true`: an apply is a call in the current \
         process, and only spawn creates a new identity.",
    );
}

/// Semantic evidence rows: "Mailbox Rust to BEAM", "Mailbox BEAM to Rust" and
/// the receive half of "Selective receive and priority".
///
/// One ordered queue and one receive cursor across the apply boundary:
/// messages queued before the apply are consumed by the applied code, a
/// self-send inside the apply is the caller's next eligible message,
/// `message_queue_len` read inside reports the caller's queue, and a
/// selective receive's save position survives an apply issued between the
/// selective receive and the receive of the skipped messages.
#[test]
fn apply_mailbox_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_mailbox",
        "convergence_apply_mailbox:run()",
        "A split mailbox shows up here as a 0 queue length inside the apply, \
         a lost self-send, or a reordered FIFO list.",
    );
}

/// Semantic evidence row: "Dictionary and flags".
///
/// The applied code reads the caller's dictionary, its writes are retained by
/// the caller, `erase/1` and `get_keys/0` agree across the boundary, and a
/// process flag set inside the apply is the caller's flag with no stale
/// native cache in between.
#[test]
fn apply_process_local_state_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_pdict",
        "convergence_apply_pdict:run()",
        "A transient-helper apply reads `undefined` for every key and loses \
         every write when the helper exits.",
    );
}

/// Semantic evidence row: "Exception and panic".
///
/// Class, reason and `catch` shape cross the apply boundary, and -- the
/// decisive observation -- the CALLER's own frame is present in the
/// stacktrace, which is only true when the raise unwound the caller's stack.
/// The `separate_process_exit` row is the control: a failure in another
/// process reports that process's stack, not this one's.
#[test]
fn apply_exception_identity_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_apply_exception",
        "convergence_apply_exception:run()",
        "`caller_frame_present` distinguishes an exception unwinding the caller's stack from forwarding another process's death.",
    );
}

/// Semantic evidence rows: the identity halves of "Local fun" and
/// "External fun", plus the design's higher-order provenance rule.
///
/// Includes OTP 27+'s creator normalisation: `erlang:fun_info(Fun, pid)`
/// reports the local `init` process for every local fun, so a captured
/// creator grants no execution identity and cannot be used as one.
/// `uniq`/`new_uniq`/`index`/`new_index` are compared directly because both
/// VMs read the same committed FunT chunk.
#[test]
fn fun_identity_matches_pinned_otp() {
    assert_matches_otp_except(
        "convergence_fun_identity",
        "convergence_fun_identity:run()",
        "A fun_info key set that differs from OTP's is a fun-representation \
         divergence. `uniq`, `new_uniq`, `index` and `new_index` come from the \
         same committed FunT chunk on both VMs, so they must be identical.",
        // DREAM returns OTP's `erts_init_process_id` CONSTANT (<0.0.0>) for a
        // local fun's creator, which is the right value on OTP because init is
        // the first process spawned there. DREAM's boot does not place `init`
        // at <0.0.0>, so the reported creator is a dead pid instead of the live
        // init process. Registered in docs/reference/otp-parity-gaps.md.
        &[
            (
                "local_creator",
                "erlang:fun_info(Fun, pid) reports a dead <0.0.0> rather than \
                 DREAM's live init process",
            ),
            (
                "received_creator",
                "erlang:fun_info(Fun, pid) reports a dead <0.0.0> rather than \
                 DREAM's live init process",
            ),
        ],
    );
}

fn metadata_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(erly_etf::Atom::from_utf8(name.as_bytes()).expect("metadata atom"))
}

fn metadata_binary_literal(bytes: &[u8]) -> String {
    format!(
        "<<{}>>",
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn metadata_input_literal(input: &EtfTerm) -> String {
    format!(
        "binary_to_term({})",
        metadata_binary_literal(&erly_etf::encode_with_prefix(input))
    )
}

fn metadata_vm() -> Vm {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("OTP code path")));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "convergence_fun_identity",
    ))
    .expect("fun metadata fixture loads");
    vm
}

fn metadata_result(vm: &Vm, fun: &EtfTerm, item: &EtfTerm) -> EtfTerm {
    selected_value::into_etf(
        selected_value::run_etf(
            vm,
            "convergence_fun_identity",
            "metadata_probe",
            &[fun.clone(), item.clone()],
        )
        .expect("fun metadata probe completes"),
    )
}

/// Import real local fun headers without acquiring a callable lease. Exact
/// metadata and /1 key order must survive wire decoding; unresolved code has
/// no function name while its digest, indices and captured values remain.
#[test]
fn fun_metadata_wire_local_matches_pinned_otp() {
    let vm = metadata_vm();
    let local = otp_oracle("convergence_fun_identity:make_local({captured,7})");
    let EtfTerm::NewFun(header) = &local else {
        panic!("fixture must return a local fun")
    };
    let mut unresolved = (**header).clone();
    unresolved.module = erly_etf::Atom::from_utf8(b"missing_metadata_module").unwrap();
    unresolved.uniq = [0; 16];
    unresolved.index = 3;
    unresolved.old_index = -17;
    unresolved.old_uniq = 99;
    // More than one continuation slice, with distinguishable ordered values.
    unresolved.free_vars = (0..70).map(EtfTerm::SmallInteger).collect();
    let unresolved = EtfTerm::new_fun(unresolved);
    let external = otp_oracle("fun lists:map/2");
    let all = metadata_atom("all");
    for fun in [&local, &unresolved, &external] {
        let call = format!(
            "convergence_fun_identity:metadata_probe({},all)",
            metadata_input_literal(fun)
        );
        assert_eq!(metadata_result(&vm, fun, &all), otp_oracle(&call));
    }
    for (fun, item) in [
        (&local, metadata_atom("not_a_fun_info_item")),
        (&local, EtfTerm::SmallInteger(42)),
        (&EtfTerm::SmallInteger(42), metadata_atom("type")),
        (&EtfTerm::SmallInteger(42), all),
    ] {
        let call = format!(
            "convergence_fun_identity:metadata_probe({},{})",
            metadata_input_literal(fun),
            metadata_input_literal(&item)
        );
        assert_eq!(metadata_result(&vm, fun, &item), otp_oracle(&call));
    }
}

/// EXPORT_EXT accepts a nonnegative small arity wider than the runtime's
/// callable arity byte. Run the actual binary decoder so 256 is not narrowed
/// by the portable ETF Export input type before either metadata BIF sees it.
#[test]
fn fun_metadata_external_wide_arity_matches_pinned_otp() {
    let vm = metadata_vm();
    let bytes = vec![
        131, 113, 119, 5, b'l', b'i', b's', b't', b's', 119, 3, b'm', b'a', b'p', 98, 0, 0, 1, 0,
    ];
    let input = EtfTerm::Tuple(vec![metadata_atom("wire"), EtfTerm::Binary(bytes.clone())]);
    let expected = otp_oracle(&format!(
        "convergence_fun_identity:metadata_probe(binary_to_term({}),arity)",
        metadata_binary_literal(&bytes)
    ));
    let actual = metadata_result(&vm, &input, &metadata_atom("arity"));
    assert_eq!(actual, expected);
    assert_eq!(
        actual,
        EtfTerm::Tuple(vec![
            EtfTerm::Tuple(vec![metadata_atom("arity"), EtfTerm::SmallInteger(0)]),
            EtfTerm::Tuple(vec![
                metadata_atom("lists"),
                metadata_atom("map"),
                EtfTerm::SmallInteger(0)
            ]),
        ])
    );
}

/// Reload makes the imported generation old without changing its name.
/// Purging that exact generation removes its name, while all header fields
/// and the captured environment remain observable from the retained fun.
#[test]
fn fun_metadata_purged_generation_matches_pinned_otp() {
    let mut vm = metadata_vm();
    let gen1 = dreamvm_test_fixtures::fixture_bytes("convergence_fun_gen_v1");
    let gen2 = dreamvm_test_fixtures::fixture_bytes("convergence_fun_gen_v2");
    vm.load_bytes(gen1).expect("metadata generation 1 loads");
    let load_gen1 = format!(
        r#"{{module,convergence_fun_gen}}=code:load_binary(convergence_fun_gen,"metadata_generation.beam",{})"#,
        metadata_binary_literal(gen1)
    );
    let fun = otp_oracle(&format!(
        "begin {load_gen1}, convergence_fun_gen:make_local() end"
    ));
    let item = EtfTerm::Tuple(vec![
        metadata_atom("purge"),
        metadata_atom("convergence_fun_gen"),
        EtfTerm::Binary(gen2.to_vec()),
    ]);
    let expected = otp_oracle(&format!(
        "begin {load_gen1}, convergence_fun_identity:metadata_probe({},{}) end",
        metadata_input_literal(&fun),
        metadata_input_literal(&item)
    ));
    let actual = metadata_result(&vm, &fun, &item);
    assert_eq!(actual, expected);
    let EtfTerm::Tuple(stages) = &actual else {
        panic!("metadata stages")
    };
    assert_eq!(
        stages[0], stages[1],
        "old generation retains exact metadata"
    );
    // code_server:do_purge/1 reports DidKill, not whether purge completed.
    assert_eq!(stages[2], metadata_atom("false"), "purge kills no process");
    let EtfTerm::Tuple(purged) = &stages[3] else {
        panic!("purged metadata")
    };
    assert_eq!(
        purged[2],
        EtfTerm::Tuple(vec![
            metadata_atom("convergence_fun_gen"),
            EtfTerm::Nil,
            EtfTerm::SmallInteger(0)
        ])
    );
}

/// Semantic evidence row: the PRIORITY half of "Selective receive and
/// priority".
///
/// OTP 28 gives a process a second arrival class that jumps ahead of
/// everything already queued. DREAM's ordering is already exact, including the
/// two-sided opt-in rule (a plain send to a priority alias is ordinary; only
/// `erlang:send(Alias, Msg, [priority])` is not), selective-receive
/// preference, and the drop of a priority send to a deactivated alias.
///
/// One row is registered as divergent: `process_info(P, priority_messages)`
/// reports `false` on DREAM after a priority alias is created, so the
/// introspection that describes the second arrival class is missing even
/// though the class itself works. That matters for convergence because ADR
/// 0045 requires standard introspection to observe ONE logical queue; an
/// arrival class invisible to `process_info` cannot be reconciled with a Rust
/// receiver's view of the same queue.
#[test]
fn priority_message_semantics_match_pinned_otp_except_the_registered_flag() {
    assert_matches_otp_except(
        "convergence_priority_messages",
        "convergence_priority_messages:run()",
        "Ordering rows are the load-bearing ones: both sides must opt in, and \
         a priority message jumps messages ALREADY queued, not just later ones.",
        &[(
            "flag_after_alias",
            "process_info(P, priority_messages) stays false after alias([priority])",
        )],
    );
}

/// R1 item 3: the application-shaped mixed target.
///
/// Identity, retained dictionary state and mailbox survive a voluntary yield,
/// a forced collection and a receive; and the served-process control answers
/// from a DIFFERENT process, which is the semantic label R1 item 5 requires
/// to stay distinct from the same-pid rows.
#[test]
fn mixed_target_matches_pinned_otp() {
    assert_matches_otp(
        "convergence_mixed_target",
        "convergence_mixed_target:run()",
        "These are the same exports the Rust-side native loop calls, so a \
         divergence here invalidates that evidence too.",
    );
}

/// Identical BEAM bytes keep a dormant local fun's code identity. A genuinely
/// different module generation must retain the old active closure until return.
#[test]
fn cached_fun_generation_identity_matches_pinned_otp() {
    let directory = fixtures_dir();
    let quoted_directory = format!("{:?}", directory.to_str().unwrap());
    let call = format!(
        r#"begin
            D = {quoted_directory},
            {{ok, Original}} = file:read_file(filename:join(D, "convergence_mixed_target.beam")),
            {{ok, Changed}} = file:read_file(filename:join(D, "convergence_mixed_target_v2.beam")),
            {{ok, Mailbox}} = file:read_file(filename:join(D, "convergence_apply_mailbox.beam")),
            {{module,convergence_apply_mailbox}} = code:load_binary(convergence_apply_mailbox,"fixture",Mailbox),
            Run = fun(Replacement) ->
                {{module,convergence_mixed_target}} = code:load_binary(convergence_mixed_target,"fixture",Original),
                Parent = self(),
                {{P, Monitor}} = spawn_monitor(fun() ->
                    F = convergence_mixed_target:cached_policy_fun(),
                    Parent ! ready,
                    receive go -> ok end,
                    put(cached_policy_resource,stock_control),
                    {{Pid,42,after_second,{{fun_capture,Captured}}}} = F(),
                    Parent ! {{done, Pid =:= self() andalso Captured =:= lists:seq(1,256)}}
                end),
                receive ready -> ok after 5000 -> error(no_ready) end,
                {{module,convergence_mixed_target}} = code:load_binary(convergence_mixed_target,"fixture",Replacement),
                P ! go,
                Wait = fun Again(0) -> error(no_started);
                           Again(N) -> case process_info(P,messages) of
                               {{messages,[{{started,nested_fun_release}}]}} -> ok;
                               _ -> timer:sleep(1), Again(N-1)
                           end end,
                Wait(5000),
                Old = erlang:check_process_code(P,convergence_mixed_target),
                Purge = code:soft_purge(convergence_mixed_target),
                P ! {{nested_fun_release,42}},
                Captured = receive {{done, Valid}} -> Valid after 5000 -> error(no_done) end,
                receive {{'DOWN',Monitor,process,P,normal}} -> ok after 5000 -> error(no_exit) end,
                {{Old,Purge,Captured,code:soft_purge(convergence_mixed_target)}}
            end,
            {{Run(Original),Run(Changed)}}
        end"#
    );
    let row = |old, purge| {
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::known(old)),
            EtfTerm::Atom(erly_symbols::Atom::known(purge)),
            EtfTerm::Atom(erly_symbols::Atom::known("true")),
            EtfTerm::Atom(erly_symbols::Atom::known("true")),
        ])
    };
    assert_eq!(
        otp_oracle(&call),
        EtfTerm::Tuple(vec![row("false", "true"), row("true", "false")])
    );
}
