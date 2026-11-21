//! Inspect the original suspended target's registers and logical stack.
//!
//! Every case runs the committed probe on the pinned OTP and on DREAM and
//! compares their complete output. The cases still ignored name the scheduler
//! behaviour, outside the inspection BIFs, that keeps DREAM's run from matching.

mod support;

use std::process::Command;
use std::time::Duration;

fn compare(entry: &str, enabled: bool) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("debugger-inspection");
    std::fs::write(
        directory.join("debugger_inspection_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("debugger_inspection_probe"),
    )
    .expect("stage only the committed inspection probe");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.root().join("bin/erl"))
        };
        if enabled {
            command.arg("+D");
        }
        let schedulers = if matches!(
            entry,
            "spinning_shape"
                | "external_shape"
                | "fun_shape"
                | "apply_shape"
                | "mixed_shape"
                | "file_fallback_shape"
                | "bif_prebody_shape"
                | "process_prebody_shape"
                | "unauthored_shape"
        ) {
            "2"
        } else {
            "1"
        };
        command
            .args(["+S", schedulers, "-noshell", "-pa"])
            .arg(&directory)
            .args(["-s", "debugger_inspection_probe", entry])
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off");
        support::run_bounded(command, Duration::from_secs(30))
    };
    let stock = run(false);
    assert!(
        !stock.timed_out,
        "pinned inspection timed out: {}",
        stock.combined()
    );
    assert_eq!(stock.code(), 0, "pinned inspection: {}", stock.combined());
    let pinned_producer = match entry {
        "unauthored_shape" => Some("unauthored=context_preserved\nunauthored_exit=killed\n"),
        "process_prebody_shape" => {
            Some("process_prebody=consistent_context\nprocess_prebody_exit=killed\n")
        }
        "bif_prebody_shape" => Some("bif_prebody=consistent_context\nbif_prebody_exit=killed\n"),
        "mixed_shape" => Some("mixed=consistent_context\nmixed_exit=killed\n"),
        "file_fallback_shape" => {
            Some("file_fallback=consistent_context\nfile_fallback_exit=killed\n")
        }
        "external_shape" => Some(
            r#"producer={external,2,[{value,-7},{value,counter}],[{1,[{function,{debugger_inspection_probe,external_spin,2}},{line,380}],#{code => {opaque,1},slots => []}},{0,'<terminate process normally>',#{code => {opaque,0},slots => []}}]}
producer_exit=killed
"#,
        ),
        "fun_shape" => Some(
            r#"producer={fun_call,3,[{value,fun debugger_inspection_probe:fun_spin/3},{value,-7},{value,counter}],[{1,[{function,{debugger_inspection_probe,fun_spin,3}},{line,381}],#{code => {opaque,1},slots => []}},{0,'<terminate process normally>',#{code => {opaque,0},slots => []}}]}
producer_exit=killed
"#,
        ),
        "apply_shape" => Some(
            r#"producer={variable_apply,4,[{value,debugger_inspection_probe},{value,apply_spin},{value,-7},{value,counter}],[{1,[{function,{debugger_inspection_probe,apply_spin,4}},{line,382}],#{code => {opaque,1},slots => []}},{0,'<terminate process normally>',#{code => {opaque,0},slots => []}}]}
producer_exit=killed
"#,
        ),
        _ => None,
    };
    if let Some(expected) = pinned_producer {
        assert_eq!(
            stock.stdout,
            expected,
            "pinned producer: {}",
            stock.combined()
        );
    } else if entry == "spinning_shape" {
        assert_eq!(stock.stdout.lines().count(), 2, "{}", stock.combined());
        assert!(
            stock
                .stdout
                .starts_with("spinning={2,[{value,-7},{value,counter}],"),
            "{}",
            stock.combined()
        );
        assert!(
            stock.stdout.ends_with("spinning_exit=killed\n"),
            "{}",
            stock.combined()
        );
    } else if entry == "flat_thresholds" {
        assert_eq!(
            stock.stdout.trim(),
            "thresholds=[{large_flat,true,true},{literal_store,true,true},{hybrid,true,true},{nested_literal,true,true}]"
        );
    } else if enabled {
        assert_eq!(stock.stdout.lines().count(), 9, "{}", stock.combined());
        assert!(stock.stdout.contains("waiting=0\n"), "{}", stock.combined());
        assert!(
            stock.stdout.contains("indices=[{-4294967296,undefined},{-1,{error,badarg}},{0,undefined},{2147483648,{error,badarg}},{4294967296,undefined},{1152921504606846976,{error,badarg}}]"),
            "{}", stock.combined()
        );
        assert!(
            stock
                .stdout
                .contains("dead=[running,running,running,running]")
        );
        assert!(stock.stdout.contains("hibernate={3,[{value,debugger_inspection_probe},{value,finish},{value,[alpha,[1,2,3]]},undefined],{too_large,10},{value,[alpha,[1,2,3]]}"));
    } else if entry == "disabled" {
        assert_eq!(
            stock.stdout.trim(),
            "disabled=[{error,undef},{error,undef},{error,undef},{error,undef}]"
        );
    }
    let actual = run(true);
    assert!(
        !actual.timed_out,
        "DREAM inspection timed out: {}",
        actual.combined()
    );
    assert_eq!(actual.code(), 0, "DREAM inspection: {}", actual.combined());
    assert_eq!(
        actual.stdout,
        stock.stdout,
        "DREAM inspection: {}",
        actual.combined()
    );
}

#[test]
fn ordinary_suspended_registers_and_frames_match_pinned_otp() {
    compare("main", true);
}

#[test]
fn disabled_inspection_raises_undef_before_argument_validation() {
    compare("disabled", false);
}

#[test]
fn suspended_graph_caps_use_original_copied_geometry() {
    compare("flat_thresholds", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1; DREAM boots that process on scheduler 2 and a pid never changes scheduler"]
fn ordinary_cross_home_loop_retains_its_actual_register_context() {
    compare("spinning_shape", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1; DREAM boots that process on scheduler 2 and a pid never changes scheduler"]
fn external_call_context_matches_original_suspended_arguments() {
    compare("external_shape", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1; DREAM boots that process on scheduler 2 and a pid never changes scheduler"]
fn fun_call_context_matches_original_suspended_arguments() {
    compare("fun_shape", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1; DREAM boots that process on scheduler 2 and a pid never changes scheduler"]
fn variable_apply_context_matches_original_suspended_arguments() {
    compare("apply_shape", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1; DREAM boots that process on scheduler 2 and a pid never changes scheduler"]
fn mixed_arity_call_context_agrees_with_the_admitted_frame() {
    compare("mixed_shape", true);
}

#[test]
fn loaded_intercept_module_fallback_keeps_the_actual_stop_context() {
    compare("file_fallback_shape", true);
}

#[test]
fn canonical_bif_prebody_keeps_the_caller_frame_and_actual_arguments() {
    compare("bif_prebody_shape", true);
}

#[test]
fn process_bif_prebody_keeps_the_caller_frame_and_original_bank() {
    compare("process_prebody_shape", true);
}

#[test]
#[ignore = "KNOWN-RED: the probe asserts process_flag(scheduler, 1) runs its caller on scheduler 1, so its queries reach the target while the target runs; DREAM boots that process on scheduler 2 and a pid never changes scheduler, so caller and target share one scheduler and every stop lands at the loop entry"]
fn unauthored_query_refusal_keeps_the_same_target_suspended_and_alive() {
    compare("unauthored_shape", true);
}
