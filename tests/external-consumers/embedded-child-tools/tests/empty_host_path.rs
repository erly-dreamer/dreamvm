use std::process::Command;

#[test]
fn mix_can_reenter_the_embedding_binary_without_host_tools() {
    let empty_path = std::env::temp_dir().join(format!(
        "dreamvm-empty-host-path-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&empty_path).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_embedded-child-tools"))
        .env_clear()
        .env("PATH", &empty_path)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir(&empty_path);

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("nested child commands used two isolated VM paths")
    );
}
