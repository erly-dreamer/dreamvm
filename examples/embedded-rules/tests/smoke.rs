use std::process::Command;

#[test]
fn rust_and_erlang_call_each_other() {
    let output = Command::new(env!("CARGO_BIN_EXE_dreamvm-embedded-rules-example"))
        .output()
        .expect("run embedded-rules example");

    assert!(
        output.status.success(),
        "example failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("example output is UTF-8"),
        "quote: net=100 service_fee=10 total=110\n"
    );
}
