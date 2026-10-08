//! Pinned OTP differential for the selected internal integer parser protocol.

use std::path::Path;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_atom_table::AtomTable;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

const MODULE: &str = "erts_internal_integer_oracle";
const MARKER: &str = "DREAM-INTEGER-ETF:";
const OTP_ARGS: &str =
    r#"{[],sentinel,"1","000","000x","12x","-ffz","123456789012345678",[$1|tail],[$0|tail],"x"}"#;

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

fn otp_case(otp: &OtpInstallation) -> (EtfTerm, EtfTerm) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Args = {OTP_ARGS}, Bin = term_to_binary({{Args,{MODULE}:run(Args)}}), \
         io:format(\"~s~s~n\", [\"{MARKER}\",binary:encode_hex(Bin)]), halt()."
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl executable"))
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(fixtures)
        .arg("-eval")
        .arg(eval)
        .output()
        .expect("run pinned OTP integer oracle");
    assert!(
        output.status.success(),
        "pinned OTP integer oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked ETF: {stdout}"));
    let term = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP integer ETF");
    let EtfTerm::Tuple(fields) = &term else {
        panic!("OTP oracle must return inputs and results");
    };
    assert_eq!(fields.len(), 2);
    (fields[0].clone(), fields[1].clone())
}

#[test]
fn selected_internal_integer_protocol_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let (input, expected) = otp_case(&otp);

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(MODULE))
        .expect("load committed integer oracle");
    let actual = vm
        .run_scheduled_etf(MODULE, "run", &[input])
        .expect("run ordinary integer oracle bytecode");
    let actual = dreamvm_etf::owned_to_etf(actual).expect("portable integer oracle result");

    let scheduler = dreamvm_sched::Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    let function = scheduler
        .atom_table()
        .intern("comparison")
        .expect("comparison atom");
    let prepared = scheduler
        .prepare_selected_direct_entry(function, &[actual, expected])
        .expect("build comparison operands under one exact VM");
    let mut values = prepared.args.into_iter();
    let mut comparison = dreamvm_term::OwnedTermExactCompareWorkspace::new(
        values.next().expect("DREAM value"),
        values.next().expect("OTP value"),
        Default::default(),
        Default::default(),
    );
    let ordering = (0..100_000)
        .find_map(|_| {
            match comparison
                .resume(256)
                .unwrap_or_else(|_| panic!("exact comparison failed"))
            {
                dreamvm_term::OwnedTermExactCompareProgress::Pending { .. } => None,
                dreamvm_term::OwnedTermExactCompareProgress::Ready { ordering, .. } => {
                    Some(ordering)
                }
            }
        })
        .expect("exact comparison completes within its bounded drive");
    assert_eq!(
        ordering,
        std::cmp::Ordering::Equal,
        "result diverged from pinned OTP"
    );
}
