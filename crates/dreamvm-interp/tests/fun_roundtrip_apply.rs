//! Wire-decoded fun apply: a closure round-tripped through
//! `term_to_binary` / `binary_to_term` then applied must resolve to its loaded
//! module's lambda and run -- it must NOT raise `badarg`.
//!
//! This is the in-VM minimal reproduction of the distributed
//! `erpc:call(Peer, Fun)` divergence (`rpc_erpc_surface_diff`): the closure
//! payload of an `erpc:call`/`erpc:multicall` ships as a `NEW_FUN_EXT` over
//! distribution, the remote spawn succeeds, but `erlang:apply(DecodedFun, [])`
//! raised `badarg` where C BEAM runs the fun. `binary_to_term` decodes a fun
//! through the SAME `dreamvm-etf` path distribution uses
//! (`conv::etf_to_dream`), producing a `FunKind::Local` closure with the
//! `u32::MAX` "resolve at call time" `fun_label` sentinel and a placeholder
//! `function` atom -- so a single-node `term_to_binary`/`binary_to_term`
//! round-trip exercises the exact resolution the fix wires up.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `erl -noshell`):
//!   roundtrip_closure/0    -> 43            (captured X = 42, body X + 1)
//!   roundtrip_zero_arity/0 -> wire_fun_ran
//!   roundtrip_call_arg/0   -> 49            (1-arg closure applied to 7)
//!   roundtrip_external/0   -> 30            (external `fun M:F/A`, add/2)

use std::process::Command;

use dreamvm::Vm;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, lower};
use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::Harness;
use dreamvm_test_toolchain::OtpInstallation;

const FIXTURE: &str = "fun_roundtrip_apply_test";

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("patched fixture atom table must have capacity")
    }
}

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("fun_roundtrip_apply_test fixture must load");
    harness
        .run_scheduled(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn with_duplicate_and_unused_funt_rows(base: &[u8]) -> Vec<u8> {
    let mut bytes = base.to_vec();
    let mut position = 12usize;
    loop {
        assert!(position + 8 <= bytes.len(), "FunT chunk must exist");
        let size =
            u32::from_be_bytes(bytes[position + 4..position + 8].try_into().unwrap()) as usize;
        if &bytes[position..position + 4] == b"FunT" {
            let payload = position + 8;
            assert_eq!(size, 100, "fixture must carry four complete FunT rows");
            assert!(
                payload + size <= bytes.len(),
                "FunT payload must be bounded"
            );
            assert_eq!(
                u32::from_be_bytes(bytes[payload..payload + 4].try_into().unwrap()),
                4,
                "fixture FunT row count drifted"
            );
            let first = payload + 4;
            let second = first + 24;
            assert_eq!(
                u32::from_be_bytes(bytes[first + 8..first + 12].try_into().unwrap()),
                26,
                "first row target label drifted"
            );
            assert_eq!(
                u32::from_be_bytes(bytes[second + 8..second + 12].try_into().unwrap()),
                24,
                "second row target label drifted"
            );
            assert_ne!(
                u32::from_be_bytes(bytes[first..first + 4].try_into().unwrap()),
                u32::from_be_bytes(bytes[second..second + 4].try_into().unwrap()),
                "the pristine rows must declare distinct function atoms"
            );
            let first_name = bytes[first..first + 4].to_vec();
            bytes[first + 12..first + 16].copy_from_slice(&37_u32.to_be_bytes());
            bytes[second..second + 4].copy_from_slice(&first_name);
            bytes[second + 12..second + 16].copy_from_slice(&37_u32.to_be_bytes());

            let unused = [
                u32::from_be_bytes(first_name.try_into().unwrap()),
                1,
                16,
                91,
                1,
                0x1234_5678,
            ]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>();
            let chunk_end = payload + size;
            bytes.splice(chunk_end..chunk_end, unused);
            bytes[payload..payload + 4].copy_from_slice(&5_u32.to_be_bytes());
            bytes[position + 4..position + 8].copy_from_slice(&124_u32.to_be_bytes());
            let form_size = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
            bytes[4..8].copy_from_slice(&form_size.checked_add(24).unwrap().to_be_bytes());
            return bytes;
        }
        position += 8 + size + (4 - size % 4) % 4;
    }
}

fn charlist(term: &Term) -> String {
    let mut bytes = Vec::new();
    let mut cursor = term.clone();
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                let ReprView::Int(byte) = head.view() else {
                    panic!("fun_to_list must return a byte list: {term:?}");
                };
                bytes.push(u8::try_from(byte).expect("fun display byte"));
                cursor = tail.clone();
            }
            _ => panic!("fun_to_list must return a proper list: {term:?}"),
        }
    }
    String::from_utf8(bytes).expect("fun display is ASCII")
}

#[test]
fn duplicate_funt_rows_match_otp_across_local_and_wire_execution() {
    let patched =
        with_duplicate_and_unused_funt_rows(dreamvm_test_fixtures::fixture_bytes(FIXTURE));
    let representation = dreamvm_loader::parse_beam(&patched).expect("patched FunT must parse");
    assert_eq!(representation.lambdas.len(), 5);
    assert_eq!(representation.lambdas[0].index, 37);
    assert_eq!(representation.lambdas[1].index, 37);
    assert_eq!(representation.lambdas[0].old_index, 0);
    assert_eq!(representation.lambdas[1].old_index, 1);
    assert_eq!(representation.lambdas[4].index, 91);
    assert_eq!(representation.lambdas[4].label, 16);
    assert_eq!(representation.lambdas[4].arity, 1);
    assert_eq!(representation.lambdas[4].num_free, 1);
    assert_eq!(representation.lambdas[4].old_uniq, 0x1234_5678);
    let atom_table = AtomTable::default();
    let lowered = lower(
        &representation,
        &TableLowerer(&atom_table),
        &BifTable::new(),
    )
    .expect("the patched complete FunT table must lower");
    let unused = lowered
        .resolve_wire_lambda(91, 0, representation.md5)
        .expect("the unreferenced source row must remain wire-resolvable");
    assert_eq!(unused.function.atom().as_str(), "module_info");
    assert_eq!(unused.fun_label, 16);
    assert_eq!(unused.old_index, 4);
    assert_eq!(unused.old_uniq, 0x1234_5678);
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("skipping pinned OTP differential: {error}");
            return;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("OTP version must match the workspace pin");
    otp.require_canonical_beam().expect("oracle must be C BEAM");
    let directory = tempfile::tempdir().expect("temporary patched fixture directory");
    let beam_path = directory.path().join("fun_roundtrip_apply_test.beam");
    std::fs::write(&beam_path, &patched).expect("write exact patched fixture");
    let eval = concat!(
        "[Path]=init:get_plain_arguments(),",
        "{ok,B}=file:read_file(Path),",
        "{module,fun_roundtrip_apply_test}=",
        "code:load_binary(fun_roundtrip_apply_test,Path,B),",
        "{Ran,Old,New,Display,Wire}=",
        "fun_roundtrip_apply_test:observe_first_closure(),",
        "Second=fun_roundtrip_apply_test:roundtrip_closure(),",
        "<<131,112,_Size:32,_Arity:8,_Uniq:16/binary,WireIndex:32,_/binary>>=Wire,",
        "G=binary_to_term(Wire),",
        "{index,GOld}=erlang:fun_info(G,index),",
        "{new_index,GNew}=erlang:fun_info(G,new_index),",
        "io:format(\"~0p\",[{Ran,Second,Old,New,Display,WireIndex,G(),GOld,GNew}]),",
        "halt(0)."
    );
    let otp_output = Command::new(otp.executable("erl").expect("pinned erl"))
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            eval,
            "-extra",
        ])
        .arg(&beam_path)
        .output()
        .expect("run pinned OTP oracle");
    assert!(
        otp_output.status.success(),
        "pinned OTP rejected the exact patched fixture: {}",
        String::from_utf8_lossy(&otp_output.stderr)
    );
    let otp_observation = String::from_utf8(otp_output.stdout).expect("OTP observation is UTF-8");

    let mut vm = Vm::new();
    vm.load_bytes(&patched).expect("patched fixture must load");
    let observation = vm
        .run_scheduled(FIXTURE, "observe_first_closure", &[])
        .expect("patched first closure must execute and expose metadata");
    let ReprView::Tuple(fields) = observation.view() else {
        panic!("observation must be a tuple: {observation:?}");
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(
        fields[0],
        Term::int(43),
        "the last duplicate row supplies the target"
    );
    let second = vm
        .run_scheduled(FIXTURE, "roundtrip_closure", &[])
        .expect("the second source ordinal must execute its canonical target");
    assert_eq!(second, Term::int(43));
    assert_eq!(fields[1], Term::int(0), "fun_info(index) uses OldIndex");
    assert_eq!(fields[2], Term::int(37), "fun_info(new_index) uses Index");
    let display = charlist(&fields[3]);
    assert!(
        display.starts_with("#Fun<fun_roundtrip_apply_test.0."),
        "fun_to_list must use OldIndex: {display}"
    );
    let wire = fields[4]
        .as_binary()
        .expect("term_to_binary returns a binary");
    let decoded_term = dreamvm_etf::binary_to_term(wire).expect("NEW_FUN_EXT must decode");
    let ReprView::Fun(decoded) = decoded_term.view() else {
        panic!("wire payload must decode to a fun");
    };
    assert_eq!(decoded.old_index, 0);
    assert_eq!(decoded.index, 37);
    let reencoded =
        dreamvm_etf::term_to_binary(&decoded_term).expect("decoded patched fun must re-encode");
    let decoded_again =
        dreamvm_etf::binary_to_term(&reencoded).expect("re-encoded patched fun must decode");
    let ReprView::Fun(decoded_again) = decoded_again.view() else {
        panic!("re-encoded payload must remain a fun");
    };
    assert_eq!(decoded_again.old_index, 0);
    assert_eq!(decoded_again.index, 37);
    let dream_observation = format!("{{43,43,0,37,\"{display}\",37,43,0,37}}");
    assert_eq!(
        dream_observation, otp_observation,
        "DREAM must match pinned OTP on the exact patched BEAM"
    );
}

#[test]
fn wire_decoded_closure_with_captured_var_applies() {
    // A 0-arity closure capturing X = 42, body `X + 1`, encoded as NEW_FUN_EXT
    // with one free var, decoded, then applied. Pre-fix this raised badarg
    // (the decoded fun's u32::MAX label + placeholder function atom resolved to
    // neither an external MFA nor a real closure label).
    assert_eq!(
        run("roundtrip_closure"),
        Term::from(43i64),
        "a wire-decoded closure capturing a free var must resolve to its loaded \
         lambda and run (OTP 29.0.5: 43), not raise badarg"
    );
}

#[test]
fn wire_decoded_zero_capture_closure_applies() {
    // A 0-arity, 0-capture closure: the simplest NEW_FUN_EXT shape.
    assert_eq!(
        run("roundtrip_zero_arity"),
        atom("wire_fun_ran"),
        "a wire-decoded 0-capture closure must run (OTP 29.0.5: wire_fun_ran)"
    );
}

#[test]
fn wire_decoded_closure_applied_to_argument() {
    // A 1-arity closure round-tripped then applied to 7 (body N * 7 = 49).
    // Covers the wire-decoded fun's callable arity + the call-arg register
    // layout, not just the 0-arity path.
    assert_eq!(
        run("roundtrip_call_arg"),
        Term::from(49i64),
        "a wire-decoded 1-arity closure must apply to its argument (OTP 29.0.5: 49)"
    );
}

#[test]
fn wire_decoded_external_fun_applies() {
    // An external `fun M:F/A` (EXPORT_EXT) round-tripped then applied. This
    // path already dispatched by MFA; pinned so the local-fun fix does not
    // regress external-fun resolution.
    assert_eq!(
        run("roundtrip_external"),
        Term::from(30i64),
        "a wire-decoded external `fun M:F/A` must still dispatch by MFA \
         (OTP 29.0.5: 30)"
    );
}
