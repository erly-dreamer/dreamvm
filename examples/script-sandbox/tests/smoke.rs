#![forbid(unsafe_code)]

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const EXPECTED_STDOUT: &str = "\
quote: tag=ok net=100 fee=10 total=110
fib(20): 6765
os:cmd blocked: true
self() blocked: true
direct erlang:self blocked: true
infinite loop bounded: true
binary bomb bounded: true
";

#[test]
fn script_sandbox_runs_hermetically_with_zero_tokio_or_otp() {
    let source = std::path::Path::new(env!("CARGO_BIN_EXE_dreamvm-script-sandbox-example"));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let clean = std::env::temp_dir().join(format!(
        "dreamvm-script-sandbox-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&clean).expect("create clean runtime directory");
    let executable = clean.join(
        source
            .file_name()
            .expect("example executable has a file name"),
    );
    std::fs::copy(source, &executable).expect("copy only the example executable");

    let output = Command::new(&executable)
        .current_dir(&clean)
        .env_clear()
        .output()
        .expect("run script-sandbox example");

    std::fs::remove_dir_all(&clean).expect("remove clean runtime directory");

    assert!(
        output.status.success(),
        "example failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("example output is UTF-8"),
        EXPECTED_STDOUT
    );
}
