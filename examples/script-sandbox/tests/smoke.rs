#![forbid(unsafe_code)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXPECTED_STDOUT: &str = "\
quote: tag=ok net=100 fee=10 total=110
fib(20): 6765
os:cmd blocked: true
self() blocked: true
direct erlang:self blocked: true
infinite loop bounded: true
binary bomb bounded: true
";

struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn copied_binary_runs_in_clean_directory_with_cleared_environment() -> io::Result<()> {
    let source = Path::new(env!("CARGO_BIN_EXE_dreamvm-script-sandbox-example"));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let scratch = std::env::temp_dir().join(format!(
        "dreamvm-script-sandbox-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir(&scratch)?;
    let scratch = ScratchDir(scratch);
    let clean = scratch.0.join("run");
    fs::create_dir(&clean)?;
    let executable = clean.join(
        source
            .file_name()
            .expect("example executable has a file name"),
    );
    fs::copy(source, &executable)?;

    // Capture output outside the working directory without pipes to drain.
    let stdout = scratch.0.join("stdout");
    let stderr = scratch.0.join("stderr");
    let mut child = Command::new(&executable)
        .current_dir(&clean)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?)
        .spawn()?;

    let timeout = Duration::from_secs(10);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            status => break status,
        }
    };
    if !matches!(status, Ok(Some(_))) {
        child.kill()?;
        child.wait()?;
    }

    let output = fs::read(stdout)?;
    let diagnostics = fs::read(stderr)?;
    let status = status?.unwrap_or_else(|| {
        panic!(
            "example timed out after {timeout:?}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output),
            String::from_utf8_lossy(&diagnostics)
        )
    });

    assert!(
        status.success(),
        "example failed ({status}):\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output),
        String::from_utf8_lossy(&diagnostics)
    );
    assert_eq!(
        String::from_utf8(output).expect("example output is UTF-8"),
        EXPECTED_STDOUT
    );
    Ok(())
}
