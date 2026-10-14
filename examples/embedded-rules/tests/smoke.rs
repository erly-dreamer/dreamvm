use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn rust_and_erlang_call_each_other() {
    let source = std::path::Path::new(env!("CARGO_BIN_EXE_dreamvm-embedded-rules-example"));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let clean = std::env::temp_dir().join(format!(
        "dreamvm-embedded-rules-{}-{unique}",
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
        .expect("run embedded-rules example");

    std::fs::remove_dir_all(&clean).expect("remove clean runtime directory");

    assert!(
        output.status.success(),
        "example failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("example output is UTF-8"),
        "quote: net=100 service_fee=10 total=110\nasync: same_pid=true dictionary=true unread=7 total=110\nthread: same_pid=true dictionary=true unread=7 total=110\n"
    );
}
