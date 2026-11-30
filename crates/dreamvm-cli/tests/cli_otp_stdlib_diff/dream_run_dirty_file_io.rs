//! Under `dreamvm run`, a file read that waits on its source leaves the
//! scheduler to other processes, as OTP runs `prim_file` reads on its dirty
//! I/O schedulers. The source is a FIFO whose writer holds its data back.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::output_bounded;

#[allow(unused_imports)]
use crate::support;

const PROBE: &str = r#"-module(slow_read_probe).
-export([main/1]).

%% Reads the FIFO at Path in one process while a beater process wakes every
%% 5 ms, then answers {Data, LongestGapMs}.
main(Path) ->
    Self = self(),
    Beater = spawn(fun() -> Self ! beating, beat(erlang:monotonic_time(millisecond), 0) end),
    receive beating -> ok end,
    spawn(fun() ->
        {ok, Fd} = file:open(Path, [read, raw, binary]),
        Self ! {done, file:read(Fd, 5)}
    end),
    receive {done, {ok, Data}} -> ok end,
    Beater ! {stop, Self},
    receive {gap, Gap} -> {Data, Gap} end.

beat(Last, Gap) ->
    receive
        {stop, From} ->
            From ! {gap, max(Gap, erlang:monotonic_time(millisecond) - Last)}
    after 5 ->
        Now = erlang:monotonic_time(millisecond),
        beat(Now, max(Gap, Now - Last))
    end.
"#;

/// How long the writer holds its data back once the reader has opened.
const WRITER_DELAY: Duration = Duration::from_millis(1500);

/// Opens the FIFO for writing once a reader has it open, writes `hello`
/// after [`WRITER_DELAY`], and closes it. Gives up after `deadline` if no
/// reader comes, so a failed run cannot leave it waiting.
fn delayed_writer(path: PathBuf, deadline: Duration) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let give_up = Instant::now() + deadline;
        let mut fifo = loop {
            // A non-blocking open fails until a reader has the FIFO open.
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
                .open(&path)
            {
                Ok(fifo) => break fifo,
                Err(_) if Instant::now() < give_up => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return false,
            }
        };
        std::thread::sleep(WRITER_DELAY);
        fifo.write_all(b"hello").is_ok()
    })
}

/// `path` as a charlist term `[C, ...]`, which `dreamvm run` parses as an
/// argument.
fn charlist_term(path: &str) -> String {
    let chars: Vec<String> = path.bytes().map(|b| b.to_string()).collect();
    format!("[{}]", chars.join(","))
}

/// Runs the probe under `dreamvm run`, with `DREAMVM_SCHEDULERS` set to
/// `schedulers` when given, and answers the longest gap another process saw
/// while the read waited.
fn probe_gap(schedulers: Option<&str>) -> Option<u64> {
    let otp = support::canonical_otp()?;
    let dir = tempfile::tempdir().expect("temp dir");
    support::erlc(
        &otp.executable("erlc").expect("erlc"),
        dir.path(),
        &[("slow_read_probe", PROBE)],
    );
    let fifo = dir.path().join("slow.fifo");
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .expect("mkfifo");
    let writer = delayed_writer(fifo.clone(), Duration::from_secs(20));

    let mut command = Command::new(support::dream_bin());
    command
        .current_dir(dir.path())
        .args(["run", "--pa"])
        .arg(dir.path())
        .arg("slow_read_probe:main/1")
        .arg(charlist_term(fifo.to_str().expect("UTF-8 path")))
        .env("RUST_LOG", "off");
    if let Some(schedulers) = schedulers {
        command.env("DREAMVM_SCHEDULERS", schedulers);
    }
    let out = output_bounded(&mut command, Duration::from_secs(60));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        writer.join().expect("writer thread"),
        "the probe never opened the FIFO: {stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let gap = stdout
        .trim()
        .strip_prefix("{<<\"hello\">>,")
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|gap| gap.parse().ok())
        .unwrap_or_else(|| panic!("unexpected probe result: {stdout}"));
    Some(gap)
}

#[test]
fn a_waiting_file_read_under_dreamvm_run_leaves_the_scheduler_to_other_processes() {
    let Some(gap) = probe_gap(None) else {
        return;
    };
    // Inline, the read holds the reader's scheduler for the whole delay.
    assert!(
        gap < 500,
        "a process waited {gap} ms while a file read waited under `dreamvm run`"
    );
}

#[test]
fn a_waiting_file_read_on_one_scheduler_leaves_it_to_other_processes() {
    let Some(gap) = probe_gap(Some("1")) else {
        return;
    };
    assert!(
        gap < 500,
        "a process waited {gap} ms while a file read waited under `dreamvm run` \
         with one scheduler"
    );
}
