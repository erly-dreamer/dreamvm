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
                // heart.c:277-293 reads the value with `sscanf("%i")` and
                // accepts 11..=65535; anything else keeps the default, without
                // a diagnostic.
                "-ht" => {
                    if let Some(value) = args
                        .get(index + 1)
                        .and_then(|v| scan_c_integer(v.as_bytes()))
                        .and_then(|v| u64::try_from(v).ok())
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

/// `bytes` without the leading C whitespace `sscanf` and `atoi` skip.
fn skip_c_space(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&byte| !crate::is_c_space(byte))
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// C `sscanf(text, "%i", &n)`: optional leading space and sign, then a decimal,
/// `0x` hexadecimal or `0` octal integer. Text after the integer is ignored and
/// a value too large for `i64` saturates, which every range check rejects.
/// `None` when no integer starts the text.
fn scan_c_integer(text: &[u8]) -> Option<i64> {
    let bytes = skip_c_space(text);
    let (negative, bytes) = match bytes.split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, bytes),
    };
    let (radix, digits) = match bytes {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => {
            (16, rest)
        }
        [b'0', ..] => (8, bytes),
        _ => (10, bytes),
    };
    let mut value: Option<i64> = None;
    for digit in digits
        .iter()
        .map_while(|&byte| char::from(byte).to_digit(radix))
    {
        value = Some(
            value
                .unwrap_or(0)
                .saturating_mul(i64::from(radix))
                .saturating_add(i64::from(digit)),
        );
    }
    value.map(|value| if negative { -value } else { value })
}

/// C `atoi`: the leading decimal integer of `text` after C whitespace, or 0
/// when there is none.
///
/// A value outside the `int` range saturates at `i32::MAX` / `i32::MIN`. C
/// leaves that case undefined, and glibc truncates the `long` result, so
/// `4294967296` wraps to `0` and would turn a very long crash-dump wait into no
/// wait at all. DREAM keeps the sign and magnitude of what the operator wrote.
fn c_atoi(text: &[u8]) -> i32 {
    let bytes = skip_c_space(text);
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(b'+') => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    let magnitude = digits
        .iter()
        .map_while(|&byte| char::from(byte).to_digit(10))
        .fold(0_i64, |acc, digit| {
            acc.saturating_mul(10).saturating_add(i64::from(digit))
        });
    let value = if negative { -magnitude } else { magnitude };
    i32::try_from(value).unwrap_or(if negative { i32::MIN } else { i32::MAX })
}

/// How long a crash dump may delay the reboot for `ERL_CRASH_DUMP_SECONDS`
/// text: the seconds `atoi` reads, and the bound they set on the readiness
/// wait. A negative value means no bound, as `wait_until_close_write_or_env_tmo`
/// treats `tmo < 0`.
fn crash_dump_wait(value: &[u8]) -> (i32, Option<Duration>) {
    let seconds = c_atoi(value);
    (
        seconds,
        u64::try_from(seconds).ok().map(Duration::from_secs),
    )
}

#[cfg(unix)]
struct State {
    settings: Settings,
    /// The `SET_CMD` override. Empty means fall back to `HEART_COMMAND`.
    command: Vec<u8>,
    /// When the last beat arrived; `message_loop` starts it.
    last_beat: Instant,
    /// Where the VM's messages arrive.
    input: rustix::fd::BorrowedFd<'static>,
    /// Where replies to the VM go.
    output: rustix::fd::BorrowedFd<'static>,
}

#[cfg(unix)]
impl State {
    fn new(settings: Settings) -> Self {
        Self::with_io(settings, rustix::stdio::stdin(), rustix::stdio::stdout())
    }

    fn with_io(
        settings: Settings,
        input: rustix::fd::BorrowedFd<'static>,
        output: rustix::fd::BorrowedFd<'static>,
    ) -> Self {
        Self {
            settings,
            command: Vec::new(),
            last_beat: Instant::now(),
            input,
            output,
        }
    }

    /// heart.c's `message_loop`. The beat clock starts here, after the startup
    /// acknowledgement (heart.c:373-375), so a slow acknowledgement does not
    /// spend the VM's first interval. The deadline is re-checked on every pass,
    /// before any message is read, so a stream that goes quiet is noticed
    /// within one poll interval of the timeout.
    fn message_loop(&mut self) -> Reason {
        self.last_beat = Instant::now();
        loop {
            let readable = match wait_for_input(self.input, Some(POLL_INTERVAL)) {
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
                self.reply(HEART_ACK, &[]);
                None
            }
            CLEAR_CMD => {
                self.command.clear();
                self.reply(HEART_ACK, &[]);
                None
            }
            GET_CMD => {
                let reply = self.reboot_command().unwrap_or_default();
                // heart.c refuses to send a command it could not have
                // received, and does not treat the refusal as an error.
                if reply.len() < MAX_FRAME {
                    self.reply(HEART_CMD, &reply);
                }
                None
            }
            PREPARING_CRASH => {
                print_error("Erlang is crashing .. (waiting for crash dump file)");
                Some(Reason::Crashing)
            }
            // heart.c ignores every other operation.
            _ => None,
        }
    }

    /// Answer a request. heart.c ignores the write result (`notify_ack` and
    /// `heart_cmd_reply` at heart.c:455-473), so a reply the VM never reads
    /// does not end the watch: a VM that has gone away shows up as end-of-file
    /// or a missed beat on the next pass, and the reboot path runs then.
    fn reply(&mut self, operation: u8, body: &[u8]) {
        let _ = self.write_message(operation, body);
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
            // The variable only has to be set: heart.c reads it with `atoi`, so
            // text that is not a number waits zero seconds.
            if let Some(value) = std::env::var_os("ERL_CRASH_DUMP_SECONDS") {
                let (seconds, bound) = crash_dump_wait(value.as_bytes());
                print_error(&format!(
                    "Waiting for dump - timeout set to {seconds} seconds."
                ));
                // One readiness wait, as heart.c: any activity on the port,
                // a heartbeat included, ends it.
                let _ = wait_for_input(self.input, bound);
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
        if !read_exact_or_eof(self.input, &mut header)? {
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
                if !read_exact_or_eof(self.input, &mut scratch[..chunk])? {
                    return Ok(Frame::Eof);
                }
                remaining -= chunk;
            }
            return Ok(Frame::Ignored);
        }
        let mut payload = vec![0_u8; length];
        if !read_exact_or_eof(self.input, &mut payload)? {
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
        let mut rest = frame.as_slice();
        while !rest.is_empty() {
            match rustix::io::write(self.output, rest) {
                Ok(0) => return Err(std::io::Error::other("heart reply made no progress")),
                Ok(count) => rest = &rest[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// The longest single `poll` wait, about 23 days. Some platforms take the
/// timeout as signed 32-bit milliseconds, which `i32::MAX` seconds overflows
/// into `EINVAL`, so a longer wait is made of several of these.
#[cfg(unix)]
const MAX_POLL_CHUNK: Duration = Duration::from_secs(2_000_000);

/// Wait until `input` has something to read, or `timeout` elapses; `None`
/// waits without a bound. `Ok(false)` means the time ran out, or a signal
/// interrupted the wait.
#[cfg(unix)]
fn wait_for_input(
    input: rustix::fd::BorrowedFd<'_>,
    timeout: Option<Duration>,
) -> Result<bool, rustix::io::Errno> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        // `None` waits without a bound; otherwise wait one chunk toward the deadline.
        let chunk = deadline
            .map(|deadline| next_poll_chunk(deadline.saturating_duration_since(Instant::now())));
        let wait = chunk.map(|(wait, _)| Timespec {
            tv_sec: wait.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: wait.subsec_nanos().into(),
        });
        let mut fds = [PollFd::new(
            &input,
            PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
        )];
        match poll(&mut fds, wait.as_ref()) {
            // This chunk ran out short of the deadline: wait the next one.
            Ok(0) if chunk.is_some_and(|(_, reaches_deadline)| !reaches_deadline) => {}
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(rustix::io::Errno::INTR) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
}

/// One `poll` wait toward a deadline `remaining` away: the time to wait now,
/// and whether it reaches the deadline.
#[cfg(unix)]
fn next_poll_chunk(remaining: Duration) -> (Duration, bool) {
    if remaining > MAX_POLL_CHUNK {
        (MAX_POLL_CHUNK, false)
    } else {
        (remaining, true)
    }
}

/// Fill `buffer` from `input`. `Ok(false)` means end-of-file.
///
/// The read goes to the raw descriptor, never through a buffered reader. The
/// loop's readiness check polls that same descriptor, so any byte parked in a
/// userspace buffer would be invisible to it: two messages delivered in one
/// write would leave the second unanswered until unrelated traffic arrived,
/// and `heart:get_cmd/0`, which blocks on its reply, would hang the node until
/// this program's own beat timeout killed it.
#[cfg(unix)]
fn read_exact_or_eof(
    input: rustix::fd::BorrowedFd<'_>,
    buffer: &mut [u8],
) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buffer.len() {
        match rustix::io::read(input, &mut buffer[filled..]) {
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

    /// heart.c scans `-ht` with `sscanf("%i")`: hexadecimal, octal, leading
    /// space and trailing text are all accepted before the range check.
    #[test]
    fn heart_timeout_uses_the_c_integer_grammar() {
        let timeout = |value: &str| {
            Settings::parse(&["-ht".to_owned(), value.to_owned()])
                .beat_timeout
                .as_secs()
        };
        assert_eq!(timeout("0x1e"), 30);
        assert_eq!(timeout("0X1E"), 30);
        assert_eq!(timeout("036"), 30);
        assert_eq!(timeout(" 40"), 40);
        assert_eq!(timeout("30seconds"), 30);
        assert_eq!(timeout("+30"), 30);
        for rejected in [
            "0x0a",
            "012",
            "-30",
            "99999999999999999999",
            "",
            "x30",
            "0x",
        ] {
            assert_eq!(
                timeout(rejected),
                DEFAULT_BEAT_TIMEOUT,
                "-ht {rejected:?} must leave the default in place"
            );
        }
    }

    /// `ERL_CRASH_DUMP_SECONDS` is read with `atoi`: a prefix counts, and text
    /// without digits is zero. Vertical tab and form feed are C whitespace.
    #[test]
    fn crash_dump_seconds_follow_atoi() {
        assert_eq!(c_atoi(b"30"), 30);
        assert_eq!(c_atoi(b"  12abc"), 12);
        assert_eq!(c_atoi(b"\x0b\x0c\t30"), 30);
        assert_eq!(c_atoi(b"-1"), -1);
        assert_eq!(c_atoi(b"+7"), 7);
        assert_eq!(c_atoi(b"soon"), 0);
        assert_eq!(c_atoi(b""), 0);
        assert_eq!(c_atoi(b"99999999999999"), i32::MAX);
        assert_eq!(c_atoi(b"-99999999999999"), i32::MIN);
    }

    /// Values past `int` saturate where glibc's `atoi` would wrap
    /// (`4294967296` to `0`): the wait stays as long as asked, and the
    /// readiness wait takes the parsed value, not the text.
    #[test]
    fn crash_dump_wait_saturates_instead_of_wrapping() {
        assert_eq!(
            crash_dump_wait(b"4294967296"),
            (i32::MAX, Some(Duration::from_secs(i32::MAX as u64)))
        );
        assert_eq!(
            crash_dump_wait(b"\x0b30"),
            (30, Some(Duration::from_secs(30)))
        );
        assert_eq!(crash_dump_wait(b"0"), (0, Some(Duration::ZERO)));
        assert_eq!(crash_dump_wait(b"soon"), (0, Some(Duration::ZERO)));
        assert_eq!(crash_dump_wait(b"-5"), (-5, None));
    }

    /// A wait longer than the platform's `poll` timeout is split into chunks
    /// that each fit, and only the last reaches the deadline.
    #[cfg(unix)]
    #[test]
    fn long_waits_are_polled_in_bounded_chunks() {
        let max = Duration::from_secs(i32::MAX as u64);
        let mut remaining = max;
        let mut chunks = 0;
        loop {
            let (wait, last) = next_poll_chunk(remaining);
            assert!(wait <= MAX_POLL_CHUNK);
            assert!(
                wait.as_millis() <= i32::MAX as u128,
                "fits signed milliseconds"
            );
            chunks += 1;
            if last {
                assert_eq!(wait, remaining);
                break;
            }
            remaining -= wait;
        }
        assert_eq!(chunks, 1074);
        assert_eq!(
            next_poll_chunk(Duration::from_secs(30)),
            (Duration::from_secs(30), true)
        );
        assert_eq!(next_poll_chunk(Duration::ZERO), (Duration::ZERO, true));
        assert_eq!(next_poll_chunk(MAX_POLL_CHUNK), (MAX_POLL_CHUNK, true));
    }

    /// `\x0b` (vertical tab) is C whitespace, so `%i` skips it where Rust's
    /// ASCII whitespace would not.
    #[test]
    fn heart_timeout_skips_vertical_tab_and_form_feed() {
        let timeout = |value: &str| {
            Settings::parse(&["-ht".to_owned(), value.to_owned()])
                .beat_timeout
                .as_secs()
        };
        assert_eq!(timeout("\x0b30"), 30);
        assert_eq!(timeout("\x0c\x0b 0x1e"), 30);
    }

    fn leak(fd: rustix::fd::OwnedFd) -> rustix::fd::BorrowedFd<'static> {
        use rustix::fd::AsFd;
        let fd: &'static rustix::fd::OwnedFd = Box::leak(Box::new(fd));
        fd.as_fd()
    }

    /// A VM-to-heart pipe holding `frames`, as the VM would have written them.
    fn queued_frames(frames: &[&[u8]]) -> rustix::fd::BorrowedFd<'static> {
        let (read, write) = rustix::pipe::pipe().expect("pipe");
        for frame in frames {
            let length = u16::try_from(frame.len())
                .expect("short frame")
                .to_be_bytes();
            rustix::io::write(&write, &length).expect("write length");
            rustix::io::write(&write, frame).expect("write frame");
        }
        drop(write);
        leak(read)
    }

    /// heart.c starts its beat clock after the startup acknowledgement, not
    /// when the process begins: time spent before the loop is not charged to
    /// the VM's first beat interval.
    #[test]
    fn beat_clock_starts_with_the_message_loop() {
        let (_, discarded) = rustix::pipe::pipe().expect("pipe");
        let mut state = State::with_io(
            Settings {
                beat_timeout: Duration::from_millis(100),
                kill_pid: None,
            },
            queued_frames(&[&[SHUT_DOWN]]),
            leak(discarded),
        );
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(state.message_loop(), Reason::ShutDown);
    }

    /// heart.c ignores the result of every reply it writes. A VM that stopped
    /// reading must not end the loop just because an answer could not be
    /// delivered; the loop still sees the shutdown that follows.
    #[test]
    fn failed_replies_do_not_end_the_message_loop() {
        let (closed_reader, output) = rustix::pipe::pipe().expect("pipe");
        drop(closed_reader);
        let mut state = State::with_io(
            Settings {
                beat_timeout: Duration::from_secs(30),
                kill_pid: None,
            },
            queued_frames(&[&[GET_CMD], &[SET_CMD, b'x'], &[CLEAR_CMD], &[SHUT_DOWN]]),
            leak(output),
        );
        assert_eq!(state.message_loop(), Reason::ShutDown);
    }
}
