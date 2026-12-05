//! The `heart` watchdog: OTP's external supervisor for the runtime system.
//!
//! `heart.erl` starts this program as a port with `{packet, 2}` framing and
//! beats it every few seconds. If the beats stop -- because the VM crashed,
//! was killed, or wedged badly enough that its `heart` process no longer runs
//! -- this program kills whatever is left of the VM and executes
//! `HEART_COMMAND`, which conventionally starts the node again; with no
//! reboot command set it kills nothing and only reports. That is the whole
//! capability: a watchdog that does not watch is worse than no watchdog, so
//! nothing here is stubbed. With no command to run, it says
//! `Would reboot. Terminating.` and exits, exactly as OTP's `heart` does.
//!
//! Protocol (erts/etc/common/heart.c). Every message is a 2-byte big-endian
//! length followed by a one-byte operation and an optional body:
//!
//! | op | name              | direction | meaning                          |
//! |----|-------------------|-----------|----------------------------------|
//! | 1  | `HEART_ACK`       | to VM     | this program is alive            |
//! | 2  | `HEART_BEAT`      | from VM   | the VM is alive                  |
//! | 3  | `SHUT_DOWN`       | from VM   | stop, and do not reboot          |
//! | 4  | `SET_CMD`         | from VM   | override `HEART_COMMAND`         |
//! | 5  | `CLEAR_CMD`       | from VM   | drop the override                |
//! | 6  | `GET_CMD`         | from VM   | ask for the current command      |
//! | 7  | `HEART_CMD`       | to VM     | the current command              |
//! | 8  | `PREPARING_CRASH` | from VM   | a crash dump is being written    |
//!
//! `SET_CMD` and `CLEAR_CMD` are acknowledged with `HEART_ACK`, which is what
//! `heart:set_cmd/1` and `heart:clear_cmd/0` wait for.
//!
//! Unix only: `heart` reboots by `kill(2)` and `/bin/sh -c`. Other platforms
//! get a refusal rather than a watchdog that cannot watch.

use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

/// Operation codes shared with `heart.erl` and `heart.c`.
const HEART_ACK: u8 = 1;
const HEART_BEAT: u8 = 2;
const SHUT_DOWN: u8 = 3;
const SET_CMD: u8 = 4;
const CLEAR_CMD: u8 = 5;
const GET_CMD: u8 = 6;
const HEART_CMD: u8 = 7;
const PREPARING_CRASH: u8 = 8;

/// heart.c's `MSG_BODY_SIZE`: the largest frame it accepts, operation byte
/// included. A longer frame is consumed and ignored; a command (which needs a
/// terminating byte of its own) must be shorter than this.
const MAX_FRAME: usize = 2048;

/// heart.c's `SELECT_TIMEOUT`: how often the loop re-checks the deadline even
/// with no traffic.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// heart.c's default `heart_beat_timeout`, in seconds.
const DEFAULT_BEAT_TIMEOUT: u64 = 60;

/// Why the message loop ended (heart.c's `R_*` reasons).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reason {
    /// No beat arrived within the timeout.
    Timeout,
    /// The VM closed its end of the port.
    Closed,
    /// The message stream could not be read.
    Error,
    /// The VM asked for a quiet stop. This is the only reason that does not
    /// reboot.
    ShutDown,
    /// The VM is writing a crash dump; wait for it, then reboot.
    Crashing,
}

/// One frame read from the VM.
enum Frame {
    /// The VM closed its end.
    Eof,
    /// A frame heart.c discards: no operation byte, or longer than `MAX_FRAME`.
    Ignored,
    Message(u8, Vec<u8>),
}

/// Run the `heart` compatibility entry.
#[cfg(unix)]
pub(super) fn run(args: &[String]) -> ExitCode {
    let settings = Settings::parse(args);
    let mut state = State::new(settings);

    // heart.c:349 acknowledges before reading anything; `heart:wait_ack/1`
    // blocks on it, so a late ack stalls the VM's boot.
    if let Err(error) = state.write_message(HEART_ACK, &[]) {
        print_error(&format!("cannot acknowledge the runtime system: {error}"));
        return ExitCode::FAILURE;
    }

    let reason = state.message_loop();
    state.terminate(reason);
    ExitCode::SUCCESS
}

/// `heart` reboots by sending signals and running a shell command. Neither has
/// a faithful equivalent here off Unix, and a watchdog that cannot restart the
/// node must say so rather than appear to work.
#[cfg(not(unix))]
pub(super) fn run(_args: &[String]) -> ExitCode {
    eprintln!("dreamvm: heart: the watchdog is only supported on Unix");
    ExitCode::FAILURE
}

/// Command-line settings, parsed the way heart.c's `get_arguments` parses
/// them: `-ht` and `-pid` are recognised and anything else is ignored. The
/// permissiveness is deliberate parity -- `heart.erl` builds this command line
/// itself, and OTP's own `-shutdown` is a Windows-only option its Unix build
/// silently ignores.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Settings {
    /// Largest gap between two beats before the VM is declared dead.
    beat_timeout: Duration,
    /// The VM's OS process, killed before the reboot command runs.
    kill_pid: Option<u32>,
}

impl Settings {
    fn parse(args: &[String]) -> Self {
        let mut beat_timeout = DEFAULT_BEAT_TIMEOUT;
        let mut kill_pid = None;
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                // heart.c:287-293 accepts 11..=65535 and keeps the default
                // for anything else, without a diagnostic.
                "-ht" => {
                    if let Some(value) = args.get(index + 1).and_then(|v| v.parse::<u64>().ok())
                        && (11..=65535).contains(&value)
                    {
                        beat_timeout = value;
                        eprintln!("heart_beat_timeout = {value}");
                        index += 1;
                    }
                }
                "-pid" => {
                    if let Some(value) = args.get(index + 1).and_then(|v| v.parse::<u32>().ok()) {
                        kill_pid = Some(value);
                        eprintln!("heart_beat_kill_pid = {value}");
                        index += 1;
                    }
                }
                _ => {}
            }
            index += 1;
        }
        Self {
            beat_timeout: Duration::from_secs(beat_timeout),
            kill_pid,
        }
    }
}

#[cfg(unix)]
struct State {
    settings: Settings,
    /// The `SET_CMD` override. Empty means fall back to `HEART_COMMAND`.
    command: Vec<u8>,
    last_beat: Instant,
}

#[cfg(unix)]
impl State {
    fn new(settings: Settings) -> Self {
        Self {
            settings,
            command: Vec::new(),
            last_beat: Instant::now(),
        }
    }

    /// heart.c's `message_loop`. The deadline is re-checked on every pass,
    /// before any message is read, so a stream that goes quiet is noticed
    /// within one poll interval of the timeout.
    fn message_loop(&mut self) -> Reason {
        loop {
            let readable = match wait_for_input(Some(POLL_INTERVAL)) {
                Ok(readable) => readable,
                Err(error) => {
                    print_error(&format!("error in select. {error}"));
                    return Reason::Error;
                }
            };

            let idle = self.last_beat.elapsed();
            if idle > self.settings.beat_timeout {
                print_error(&format!(
                    "heart-beat time-out, no activity for {} seconds",
                    idle.as_secs()
                ));
                return Reason::Timeout;
            }
            if !readable {
                continue;
            }

            match self.read_message() {
                Ok(Frame::Eof) => {
                    print_error("Erlang has closed.");
                    return Reason::Closed;
                }
                Ok(Frame::Ignored) => {}
                Ok(Frame::Message(operation, body)) => {
                    if let Some(reason) = self.apply(operation, &body) {
                        return reason;
                    }
                }
                Err(error) => {
                    print_error(&format!("error in read_message. {error}"));
                    return Reason::Error;
                }
            }
        }
    }

    /// Handle one message; `Some(reason)` ends the loop.
    fn apply(&mut self, operation: u8, body: &[u8]) -> Option<Reason> {
        match operation {
            HEART_BEAT => {
                self.last_beat = Instant::now();
                None
            }
            SHUT_DOWN => Some(Reason::ShutDown),
            SET_CMD => {
                // heart.c keeps the command as a C string: it ends at the
                // first NUL, and an empty string means "no override".
                let end = body
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(body.len());
                self.command = body[..end].to_vec();
                self.acknowledge()
            }
            CLEAR_CMD => {
                self.command.clear();
                self.acknowledge()
            }
            GET_CMD => {
                let reply = self.reboot_command().unwrap_or_default();
                if reply.len() >= MAX_FRAME {
                    // heart.c refuses to send a command it could not have
                    // received, and does not treat the refusal as an error.
                    return None;
                }
                match self.write_message(HEART_CMD, &reply) {
                    Ok(()) => None,
                    Err(error) => {
                        print_error(&format!("cannot send the current command: {error}"));
                        Some(Reason::Error)
                    }
                }
            }
            PREPARING_CRASH => {
                print_error("Erlang is crashing .. (waiting for crash dump file)");
                Some(Reason::Crashing)
            }
            // heart.c ignores every other operation.
            _ => None,
        }
    }

    fn acknowledge(&mut self) -> Option<Reason> {
        match self.write_message(HEART_ACK, &[]) {
            Ok(()) => None,
            Err(error) => {
                print_error(&format!("cannot acknowledge a command: {error}"));
                Some(Reason::Error)
            }
        }
    }

    /// The command that reboots the node: the `SET_CMD` override if one was
    /// given, otherwise `HEART_COMMAND`, otherwise nothing.
    ///
    /// The command is an OS byte string end to end: neither the reply size
    /// nor the shell invocation may see a lossy conversion.
    fn reboot_command(&self) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStringExt;
        if !self.command.is_empty() {
            return Some(self.command.clone());
        }
        std::env::var_os("HEART_COMMAND").map(OsStringExt::into_vec)
    }

    /// heart.c's `do_terminate`.
    fn terminate(&mut self, reason: Reason) {
        use std::os::unix::ffi::OsStrExt;
        if reason == Reason::ShutDown {
            return;
        }
        if reason == Reason::Crashing {
            // heart.c waits for the dump to finish, bounded by
            // ERL_CRASH_DUMP_SECONDS, before rebooting anyway.
            if let Ok(value) = std::env::var("ERL_CRASH_DUMP_SECONDS")
                && let Ok(seconds) = value.parse::<i64>()
            {
                print_error(&format!(
                    "Waiting for dump - timeout set to {seconds} seconds."
                ));
                let bound = if seconds < 0 {
                    None
                } else {
                    Some(Duration::from_secs(seconds.unsigned_abs()))
                };
                // One readiness wait, as heart.c: any activity on the port,
                // a heartbeat included, ends it.
                let _ = wait_for_input(bound);
            }
        }

        let Some(command) = self.reboot_command() else {
            // No command anywhere: heart.c neither kills nor reboots, and says
            // so. Do not pretend the node was restarted.
            print_error("Would reboot. Terminating.");
            return;
        };
        self.kill_old_erlang(reason);
        let status = Command::new("/bin/sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(&command))
            .status()
            .map_or(-1, std::os::unix::process::ExitStatusExt::into_raw);
        print_error(&format!(
            "Executed \"{}\" -> {status}. Terminating.",
            String::from_utf8_lossy(&command)
        ));
    }

    /// heart.c's `kill_old_erlang`: make sure the VM this program watched is
    /// gone before its replacement starts.
    fn kill_old_erlang(&self, reason: Reason) {
        use rustix::process::{Pid, Signal, kill_process, test_kill_process};

        if std::env::var("HEART_NO_KILL").as_deref() == Ok("TRUE") {
            return;
        }
        let Some(raw) = self.settings.kill_pid else {
            return;
        };
        let Some(pid) = i32::try_from(raw).ok().and_then(Pid::from_raw) else {
            return;
        };

        // A closed port usually means the VM is already on its way out. Give
        // it five seconds to finish before resorting to a signal.
        if reason == Reason::Closed {
            print_error("Wait 5 seconds for Erlang to terminate nicely");
            for _ in 0..5 {
                // Only a confirmed absence ends the wait: any other error
                // (EPERM, say) means the VM may still be there.
                if test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            print_error("Erlang still alive, kill it");
        }

        let signal = if std::env::var("HEART_KILL_SIGNAL").as_deref() == Ok("SIGABRT") {
            print_error("kill signal SIGABRT requested");
            Signal::ABORT
        } else {
            Signal::KILL
        };
        let mut delivered = kill_process(pid, signal);
        for _ in 0..5 {
            if delivered.is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
            delivered = kill_process(pid, signal);
        }
        if !matches!(delivered, Err(rustix::io::Errno::SRCH)) {
            print_error("Unable to kill old process, kill failed (tried multiple times).");
        }
    }

    /// Read one framed message, consuming a whole frame even when it is
    /// ignored so the stream never desynchronises.
    ///
    /// heart.c accepts frames of 1..=`MAX_FRAME` bytes. An empty frame or a
    /// longer one is junk: its operation is not dispatched, and a long frame
    /// is drained through a small scratch buffer rather than held in memory
    /// (`read_skip` there).
    fn read_message(&mut self) -> std::io::Result<Frame> {
        let mut header = [0_u8; 2];
        if !read_exact_or_eof(&mut header)? {
            return Ok(Frame::Eof);
        }
        let length = usize::from(u16::from_be_bytes(header));
        if length == 0 {
            return Ok(Frame::Ignored);
        }
        if length > MAX_FRAME {
            let mut scratch = [0_u8; 512];
            let mut remaining = length;
            while remaining > 0 {
                let chunk = remaining.min(scratch.len());
                if !read_exact_or_eof(&mut scratch[..chunk])? {
                    return Ok(Frame::Eof);
                }
                remaining -= chunk;
            }
            return Ok(Frame::Ignored);
        }
        let mut payload = vec![0_u8; length];
        if !read_exact_or_eof(&mut payload)? {
            return Ok(Frame::Eof);
        }
        let body = payload.split_off(1);
        Ok(Frame::Message(payload[0], body))
    }

    fn write_message(&mut self, operation: u8, body: &[u8]) -> std::io::Result<()> {
        let length = 1 + body.len();
        let mut frame = Vec::with_capacity(2 + length);
        frame.extend_from_slice(
            &u16::try_from(length)
                .map_err(|_| std::io::Error::other("heart message body is too long"))?
                .to_be_bytes(),
        );
        frame.push(operation);
        frame.extend_from_slice(body);

        // The raw descriptor, for the same reason the reads use it: no buffer
        // may sit between this program and the VM.
        let stdout = rustix::stdio::stdout();
        let mut rest = frame.as_slice();
        while !rest.is_empty() {
            match rustix::io::write(stdout, rest) {
                Ok(0) => return Err(std::io::Error::other("heart reply made no progress")),
                Ok(count) => rest = &rest[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// Wait until standard input has something to read, or `timeout` elapses;
/// `None` waits without a bound.
#[cfg(unix)]
fn wait_for_input(timeout: Option<Duration>) -> Result<bool, rustix::io::Errno> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    let stdin = rustix::stdio::stdin();
    let mut fds = [PollFd::new(
        &stdin,
        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
    )];
    let deadline = timeout.map(|timeout| Timespec {
        tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: timeout.subsec_nanos().into(),
    });
    match poll(&mut fds, deadline.as_ref()) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::INTR) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Fill `buffer` from standard input. `Ok(false)` means end-of-file.
///
/// The read goes to the raw descriptor, never through a buffered reader. The
/// loop's readiness check polls that same descriptor, so any byte parked in a
/// userspace buffer would be invisible to it: two messages delivered in one
/// write would leave the second unanswered until unrelated traffic arrived,
/// and `heart:get_cmd/0`, which blocks on its reply, would hang the node until
/// this program's own beat timeout killed it.
#[cfg(unix)]
fn read_exact_or_eof(buffer: &mut [u8]) -> std::io::Result<bool> {
    let stdin = rustix::stdio::stdin();
    let mut filled = 0;
    while filled < buffer.len() {
        match rustix::io::read(stdin, &mut buffer[filled..]) {
            Ok(0) => return Ok(false),
            Ok(count) => filled += count,
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

/// heart.c's `print_error`: the program name, a `ctime` stamp, the message,
/// and a CRLF, on standard error.
#[cfg(unix)]
fn print_error(message: &str) {
    // In process: this runs on the restart path, which must not wait on a
    // helper program.
    let stamp = jiff::Zoned::now().strftime("%a %b %e %H:%M:%S %Y");
    eprint!("heart: {stamp}: {message}\r\n");
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn arguments_follow_heart_c_bounds() {
        let parse = |args: &[&str]| {
            Settings::parse(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
        };

        assert_eq!(
            parse(&["-pid", "4321", "-ht", "30"]),
            Settings {
                beat_timeout: Duration::from_secs(30),
                kill_pid: Some(4321),
            }
        );
        // heart.c accepts 11..=65535 only, and keeps its default otherwise.
        for rejected in ["10", "0", "65536", "notanumber"] {
            assert_eq!(
                parse(&["-ht", rejected]).beat_timeout,
                Duration::from_secs(DEFAULT_BEAT_TIMEOUT),
                "-ht {rejected} must leave the default in place"
            );
        }
        // Unrecognised options are ignored, as heart.c ignores them.
        assert_eq!(
            parse(&["-shutdown", "-pid", "7"]).kill_pid,
            Some(7),
            "an unknown option must not swallow the following option"
        );
    }
}
