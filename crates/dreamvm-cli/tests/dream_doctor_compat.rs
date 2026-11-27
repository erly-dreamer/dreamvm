//! End-to-end verification for `dreamvm doctor --compat [--json]` and
//! `dreamvm:compat_report/0`, cross-checked against live pinned OTP `29.1.2`.

mod support;

use std::process::{Command, Stdio};
use std::time::Duration;

use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use serde_json::Value;

#[test]
fn doctor_compat_human_and_json_match_dreamvm_compat_report_and_live_otp() {
    let bin = support::dream_bin();

    // 1. Human-readable `dreamvm doctor --compat`.
    let mut human_cmd = Command::new(&bin);
    human_cmd.args(["doctor", "--compat"]);
    let human = output_bounded(&mut human_cmd, Duration::from_secs(10));
    assert!(
        human.status.success(),
        "dreamvm doctor --compat failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&human.stdout),
        String::from_utf8_lossy(&human.stderr)
    );
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    for needle in [
        "DREAM compatibility report (dreamvm 0.1.0-dev)",
        "29.1.2 (erts-17.1.1)",
        "1.20.5-otp-29",
        "1.19.2",
        "c_nif_dlopen:                    false",
        "small_integer_bits:              61",
        "map_iteration",
    ] {
        assert!(
            human_stdout.contains(needle),
            "human compat output missing {needle:?}:\n{human_stdout}"
        );
    }

    // 2. Machine-readable `dreamvm doctor --compat --json`.
    let mut json_cmd = Command::new(&bin);
    json_cmd.args(["doctor", "--compat", "--json"]);
    let json_run = output_bounded(&mut json_cmd, Duration::from_secs(10));
    assert!(
        json_run.status.success(),
        "dreamvm doctor --compat --json failed:\nstderr:\n{}",
        String::from_utf8_lossy(&json_run.stderr)
    );
    let parsed: Value =
        serde_json::from_slice(&json_run.stdout).expect("compat --json emits valid JSON");

    assert_eq!(parsed["toolchain"]["dreamvm_version"], "0.1.0-dev");
    assert_eq!(parsed["toolchain"]["otp_release"], "29.1.2");
    assert_eq!(parsed["toolchain"]["erts_version"], "17.1.1");
    assert_eq!(parsed["toolchain"]["elixir_version"], "1.20.5-otp-29");
    assert_eq!(parsed["toolchain"]["gleam_version"], "1.19.2");
    assert_eq!(parsed["toolchain"]["rebar3_version"], "3.25.1");
    assert_eq!(parsed["toolchain"]["rust_toolchain"], "1.100.0");
    assert_eq!(parsed["capabilities"]["jit"], true);
    assert_eq!(parsed["capabilities"]["aot"], true);
    assert_eq!(parsed["capabilities"]["distribution"], true);
    assert_eq!(parsed["capabilities"]["rustler"], true);
    let cli_c_openssl = parsed["capabilities"]["c_openssl"]
        .as_bool()
        .expect("c_openssl bool");
    let cli_c_pcre2 = parsed["capabilities"]["c_pcre2"]
        .as_bool()
        .expect("c_pcre2 bool");
    assert_eq!(parsed["boundaries"]["c_nif_dlopen"], false);
    assert_eq!(parsed["boundaries"]["erl_ddll_dlopen"], false);
    assert_eq!(parsed["boundaries"]["small_integer_bits"], 61);

    let doc_mods = parsed["matrix"]["documented_modules"]
        .as_u64()
        .expect("documented_modules u64");
    let fp_mods = parsed["matrix"]["faithful_or_partial_modules"]
        .as_u64()
        .expect("faithful_or_partial_modules u64");
    let auto_mods = parsed["matrix"]["auto_loaded_modules"]
        .as_u64()
        .expect("auto_loaded_modules u64");
    let int_mods = parsed["matrix"]["internal_or_unimplemented_modules"]
        .as_u64()
        .expect("internal_or_unimplemented_modules u64");
    assert_eq!(doc_mods, fp_mods + auto_mods + int_mods);
    let cli_bifs = parsed["matrix"]["registered_native_bifs"]
        .as_u64()
        .expect("registered_native_bifs u64");
    assert!(
        cli_bifs >= 300,
        "expected >= 300 registered native BIFs, got {cli_bifs}"
    );

    // 3. Verify `dreamvm:compat_report/0` inside a live BEAM VM and cross-check
    //    `erts_version` against canonical pinned OTP `29.1.2`.
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("OTP discovery failed: {err}"),
    };
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");

    let mut erl_cmd = Command::new(otp.executable("erl").expect("canonical erl"));
    erl_cmd
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s|~s~n\", [erlang:system_info(version), erlang:system_info(nif_version)]), halt(0).",
        ])
        .stdin(Stdio::null());
    let otp_info = output_bounded(&mut erl_cmd, Duration::from_secs(10));
    assert!(otp_info.status.success());
    let otp_line = String::from_utf8_lossy(&otp_info.stdout);
    let mut parts = otp_line.trim().split('|');
    let live_erts = parts.next().unwrap_or("");
    assert_eq!(
        parsed["toolchain"]["erts_version"].as_str(),
        Some(live_erts),
        "embedded ERTS version must match live pinned OTP 29.1.2"
    );

    let script = support::executable_tempfile(
        "dreamvm-compat-report",
        ".escript",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    true = erlang:function_exported(dreamvm, compat_report, 0),
    R = dreamvm:compat_report(),
    R = apply(dreamvm, compat_report, []),
    #{toolchain := Tc, matrix := Mx, capabilities := Cap, boundaries := Bd} = R,
    io:format("otp=~s~nerts=~s~nelixir=~s~ngleam=~s~ndoc_mods=~w~nbifs=~w~njit=~w~naot=~w~ndist=~w~nrustler=~w~nc_openssl=~w~nc_pcre2=~w~nc_nif=~w~nsmall_bits=~w~nmap_iter=~w~n", [
        maps:get(otp_release, Tc),
        maps:get(erts_version, Tc),
        maps:get(elixir_version, Tc),
        maps:get(gleam_version, Tc),
        maps:get(documented_modules, Mx),
        maps:get(registered_native_bifs, Mx),
        maps:get(jit, Cap),
        maps:get(aot, Cap),
        maps:get(distribution, Cap),
        maps:get(rustler, Cap),
        maps:get(c_openssl, Cap),
        maps:get(c_pcre2, Cap),
        maps:get(c_nif_dlopen, Bd),
        maps:get(small_integer_bits, Bd),
        lists:member(map_iteration, maps:get(bucket2_unspecified_orderings, Bd))
    ]),
    halt(0).
"#,
    );

    let mut escript_cmd = Command::new(&bin);
    escript_cmd
        .arg("escript")
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    let vm_out = output_bounded(&mut escript_cmd, Duration::from_secs(15));
    assert!(
        vm_out.status.success(),
        "dreamvm escript compat_report failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&vm_out.stdout),
        String::from_utf8_lossy(&vm_out.stderr)
    );
    let vm_stdout = String::from_utf8_lossy(&vm_out.stdout);
    let expected_lines = format!(
        "otp=29.1.2\nerts=17.1.1\nelixir=1.20.5-otp-29\ngleam=1.19.2\ndoc_mods={doc_mods}\nbifs={cli_bifs}\njit=true\naot=true\ndist=true\nrustler=true\nc_openssl={cli_c_openssl}\nc_pcre2={cli_c_pcre2}\nc_nif=false\nsmall_bits=61\nmap_iter=true"
    );
    assert_eq!(vm_stdout.trim(), expected_lines);
}
