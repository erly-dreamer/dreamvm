//! Pinned OTP differential for local erlang:spawn_opt/4 admission.

use std::path::Path;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_atom_table::AtomTable;
use dreamvm_test_toolchain::OtpInstallation;

const MODULE: &str = "selected_spawn_opt_oracle";
const MARKER: &str = "DREAM-SPAWN-ETF:";
const REFS_MARKER: &str = "DREAM-SPAWN-REFS-ETF:";

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

#[test]
fn local_spawn_opt_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Bin = term_to_binary({MODULE}:run()), \
         io:format(\"~s~s~n\", [\"{MARKER}\",binary:encode_hex(Bin)]), \
         RefsBin = term_to_binary({MODULE}:reference_words()), \
         io:format(\"~s~s~n\", [\"{REFS_MARKER}\",binary:encode_hex(RefsBin)]), halt()."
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
        .expect("run pinned OTP spawn oracle");
    assert!(
        output.status.success(),
        "pinned OTP spawn oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked ETF: {stdout}"));
    let expected = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP spawn ETF");
    let refs_hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(REFS_MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked reference ETF: {stdout}"));
    let expected_refs =
        erly_etf::decode_with_prefix(&decode_hex(refs_hex)).expect("decode OTP reference ETF");

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(MODULE))
        .expect("load committed spawn oracle");
    let actual = vm.run_scheduled(MODULE, "run", &[]).unwrap_or_else(|error| {
        match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!("ordinary spawn oracle raised {class:?} {flags:?}: reason={:?}, stacktrace={:?}",
                        dreamvm_etf::owned_to_etf(reason), dreamvm_etf::owned_to_etf(stacktrace));
                }
                error => panic!("ordinary spawn oracle failed: {error:?}"),
            },
            error => panic!("ordinary spawn oracle failed: {error:?}"),
        }
    });
    let actual = dreamvm_etf::owned_to_etf(actual).expect("portable spawn oracle result");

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

    let actual_refs = vm
        .run_scheduled(MODULE, "reference_words", &[])
        .expect("run ordinary reference fixture bytecode");
    let actual_refs = dreamvm_etf::owned_to_etf(actual_refs).expect("portable reference result");
    for (source, refs) in [("OTP", &expected_refs), ("DREAM", &actual_refs)] {
        let erly_etf::Term::Tuple(parts) = refs else {
            panic!("{source} reference fixture returned no tuple");
        };
        let [
            erly_etf::Term::Pid(parent),
            erly_etf::Term::Reference(ordinary),
            erly_etf::Term::Reference(alias),
        ] = parts.as_slice()
        else {
            panic!("{source} reference fixture returned the wrong shape");
        };
        assert_eq!(ordinary.ids().len(), 3, "{source} ordinary monitor ref");
        assert_eq!(alias.ids().len(), 5, "{source} alias monitor PID ref");
        assert_ne!(alias.ids()[1] & (1 << 16), 0, "{source} PID marker");
        if source == "DREAM" {
            assert_eq!(alias.ids()[3], (parent.id() << 4) | 3);
            assert_eq!(alias.ids()[4], parent.serial());
        }
    }
}
