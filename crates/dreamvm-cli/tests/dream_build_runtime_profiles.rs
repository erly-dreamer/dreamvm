//! Strict generated-runtime profile acceptance.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use support::dream_bin;

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/application_bundle/bundle_probe-1.0.0")
}

fn cargo_target_root() -> PathBuf {
    std::env::current_exe()
        .expect("test executable")
        .ancestors()
        .nth(3)
        .expect("Cargo target root")
        .to_path_buf()
}

fn build(profile: &str, application: bool) -> (tempfile::TempDir, PathBuf) {
    let project = tempfile::Builder::new()
        .prefix(&format!("dream-runtime-profile-{profile}-"))
        .tempdir()
        .expect("runtime profile project");
    let manifest = project.path().join("dream.build.toml");
    let output = project.path().join("dist/dreamvm");
    let application = application.then(|| {
        format!(
            "\n[[applications]]\nname = \"bundle_probe\"\nversion = \"1.0.0\"\npath = {:?}\n",
            fixture_root().display().to_string()
        )
    });
    std::fs::write(
        &manifest,
        format!(
            "[runtime]\nprofile = {profile:?}\n{}",
            application.unwrap_or_default()
        ),
    )
    .unwrap();
    let mut command = assert_cmd::Command::new(dream_bin());
    let built = command
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .args(["--scratch-dir"])
        .arg(cargo_target_root())
        .timeout(Duration::from_secs(1800))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{profile} build failed:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    (project, output)
}

fn run_clean(binary: &Path, arguments: &[&str]) -> Output {
    let clean = tempfile::Builder::new()
        .prefix("dream-runtime-profile-clean-copy-")
        .tempdir()
        .expect("clean runtime directory");
    let copied = clean.path().join("dreamvm");
    std::fs::copy(binary, &copied).unwrap();
    Command::new(copied)
        .args(arguments)
        .current_dir(clean.path())
        .env_clear()
        .env("PATH", clean.path())
        .env("HOME", clean.path())
        .env("ERL_LIBS", "")
        .output()
        .unwrap()
}

fn assert_generated_runtime_uses_raw_archives(binary: &Path, arguments: &[&str]) {
    let clean = tempfile::Builder::new()
        .prefix("dream-runtime-profile-admission-")
        .tempdir()
        .expect("clean admission directory");
    let copied = clean.path().join("dreamvm");
    let log = clean.path().join("admission.jsonl");
    std::fs::copy(binary, &copied).unwrap();
    let output = Command::new(copied)
        .args(arguments)
        .current_dir(clean.path())
        .env_clear()
        .env("PATH", clean.path())
        .env("HOME", clean.path())
        .env("ERL_LIBS", "")
        .env("DREAM_LOG", "dreamvm_code_server::load=trace")
        .env("DREAM_LOG_FORMAT", "json")
        .env("DREAM_LOG_FILE", &log)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "generated raw-archive admission probe failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let admissions: Vec<_> = std::fs::read_to_string(log)
        .expect("read generated admission log")
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| {
            let fields = event.get("fields")?;
            (event.get("target")?.as_str()? == "dreamvm_code_server::load"
                && fields.get("message")?.as_str()? == "module prepared")
                .then(|| fields.get("admission")?.as_str().map(str::to_owned))?
        })
        .collect();
    assert!(
        !admissions.is_empty(),
        "generated runtime emitted no module-admission evidence"
    );
    assert!(
        admissions
            .iter()
            .all(|admission| admission == "not_considered"),
        "generated runtime unexpectedly considered a BootImage: {admissions:?}"
    );
}

fn assert_doctor_reports(binary: &Path, expected: &[&str]) -> String {
    let output = run_clean(binary, &["doctor"]);
    assert!(
        output.status.success(),
        "doctor failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("doctor output is UTF-8");
    for needle in expected {
        assert!(
            stdout.contains(needle),
            "doctor output omitted {needle:?}:\n{stdout}"
        );
    }
    stdout
}

#[test]
#[ignore = "assembles three release executables; run in the strict acceptance lane"]
fn generated_profiles_carry_only_their_selected_runtime_contents() {
    let (_minimal_dir, minimal) = build("minimal", false);
    let (_otp_dir, otp) = build("otp", true);
    let (_elixir_dir, elixir) = build("elixir", true);

    assert_doctor_reports(&minimal, &["no runtime archives"]);
    let minimal_run = run_clean(&minimal, &["erl", "-noshell", "-eval", "halt(0)."]);
    assert!(!minimal_run.status.success());
    assert!(
        String::from_utf8_lossy(&minimal_run.stderr).contains("no embedded OTP"),
        "minimal unexpectedly resolved OTP:\n{}",
        String::from_utf8_lossy(&minimal_run.stderr)
    );
    let minimal_elixir = run_clean(&minimal, &["elixir", "--eval", "IO.puts(:nope)"]);
    assert!(!minimal_elixir.status.success());
    assert!(
        String::from_utf8_lossy(&minimal_elixir.stderr).contains("no Elixir installation"),
        "minimal unexpectedly resolved Elixir:\n{}",
        String::from_utf8_lossy(&minimal_elixir.stderr)
    );

    let otp_run = run_clean(
        &otp,
        &[
            "erl",
            "-noshell",
            "-eval",
            &support::wrap_eval_diagnostics(
                "I=dreamvm:build_info(),io:format(\"PROFILE=~s OTP_SHA=~B ELIXIR_SHA=~p APP=~p~n\",[maps:get(runtime_profile,I),byte_size(maps:get(otp_archive_sha256,I)),maps:get(elixir_archive_sha256,I),bundle_probe:ping()]),halt(0).",
            ),
        ],
    );
    assert!(
        otp_run.status.success(),
        "{}",
        String::from_utf8_lossy(&otp_run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&otp_run.stdout)
            .contains("PROFILE=otp OTP_SHA=64 ELIXIR_SHA=undefined APP=pong")
    );
    assert_doctor_reports(&otp, &["OTP archive"]);
    assert_generated_runtime_uses_raw_archives(&otp, &["erl", "-noshell", "-eval", "halt(0)."]);
    let otp_elixir = run_clean(&otp, &["elixir", "--eval", "IO.puts(Enum.sum([1,2]))"]);
    assert!(!otp_elixir.status.success());
    assert!(String::from_utf8_lossy(&otp_elixir.stderr).contains("no Elixir installation"));

    let elixir_run = run_clean(
        &elixir,
        &[
            "elixir",
            "--eval",
            "info = :dreamvm.build_info(); IO.puts(\"ELIXIR=#{Enum.sum([1,2,3])} OTP_SHA=#{byte_size(info.otp_archive_sha256)} ELIXIR_SHA=#{byte_size(info.elixir_archive_sha256)}\")",
        ],
    );
    assert!(
        elixir_run.status.success(),
        "{}",
        String::from_utf8_lossy(&elixir_run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&elixir_run.stdout).contains("ELIXIR=6 OTP_SHA=64 ELIXIR_SHA=64")
    );
    assert_doctor_reports(&elixir, &["OTP archive", "Elixir archive"]);
    assert_generated_runtime_uses_raw_archives(&elixir, &["elixir", "--eval", "IO.write(:ok)"]);

    let minimal_size = std::fs::metadata(minimal).unwrap().len();
    let otp_size = std::fs::metadata(otp).unwrap().len();
    let elixir_size = std::fs::metadata(elixir).unwrap().len();
    assert!(
        minimal_size < otp_size,
        "minimal must not carry the OTP archive"
    );
    assert!(
        otp_size < elixir_size,
        "otp must not carry the Elixir archive"
    );
}
