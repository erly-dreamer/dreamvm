//! In-VM `trace_file_drv`, the `runtime_tools` trace port behind
//! `dbg:trace_port(file, _)`.
//!
//! The driver (`lib/runtime_tools/c_src/trace_file_drv.c`) writes each trace
//! message the VM sends it to a file as a frame `<<0, Size:32, Term/binary>>`,
//! the format `trace_ip_drv` sends and `dbg:trace_client/2` reads. Frames
//! collect in a buffer that is written out when it fills, on
//! `port_control(Port, $f, [])` (which answers `[0]`), and when the port
//! closes.
//!
//! The start command is `"trace_file_drv n <Filename>"`, or for a wrapping
//! log `"trace_file_drv w <Size> <Cnt> <Time> <Tail> n <Filename>"`. A
//! wrapping log inserts a counter at byte `Tail` of the name, so the files
//! are `<Head>0<Rest>` up to `<Head><Cnt><Rest>` and then `<Head>0<Rest>`
//! again. It moves to the next file once the current one holds `Size` bytes,
//! or every `Time` milliseconds when `Time` is not 0. After `Cnt` moves it
//! deletes the oldest file each time. A file that cannot be opened, or a
//! write that fails, ends the port with the POSIX error. Only regular files
//! are written: an existing special file is refused with `EINVAL`, where OTP
//! would open it, because the open runs in the calling process's turn.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_actor::io_port_driver::{IoTrapHost, PortDriver, PortTable, SyncWriteOutcome};
use dreamvm_core_word::{ATOM_BADARG, AtomTable, RawWord};

use crate::port::errno::errno_name;

/// `BUFSIZ * 8` on the platforms OTP builds the driver for.
const BUFFER_SIZE: usize = 8192 * 8;
/// The driver's `trace_file_control` command byte for "flush" (`$f`).
const CONTROL_FLUSH: u32 = b'f' as u32;
/// `MAXPATHLEN` on Linux; the driver refuses longer names with `ENAMETOOLONG`.
const MAX_PATH_LEN: usize = 4096;
const ENAMETOOLONG: i32 = 36;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why `trace_file_drv` could not start.
#[derive(Debug)]
pub enum TraceFileStartError {
    /// The command does not parse (`ERL_DRV_ERROR_BADARG`).
    BadArg,
    /// The file could not be opened (`ERL_DRV_ERROR_ERRNO`).
    Io(io::Error),
}

/// A wrapping log's file name with its counter (`TraceFileName`).
#[derive(Clone)]
struct FileName {
    name: Vec<u8>,
    /// Where the counter starts.
    suffix: usize,
    /// Where the part after the counter starts.
    tail: usize,
    /// The counter, `0..=n`.
    cnt: u32,
    n: u32,
}

impl FileName {
    /// `next_name`: counts `""`, `"0"`, ..., `"<n>"`, `"0"`, ...
    fn advance(&mut self) {
        if self.cnt >= self.n {
            self.cnt = 0;
            self.name.splice(self.suffix..self.tail, *b"0");
            self.tail = self.suffix + 1;
            return;
        }
        self.cnt += 1;
        let mut i = self.tail;
        while i > self.suffix {
            i -= 1;
            if self.name[i] < b'9' {
                self.name[i] += 1;
                return;
            }
            self.name[i] = b'0';
        }
        // From "99..9" to "100..0": one more digit.
        self.name.insert(self.tail, b'0');
        self.tail += 1;
        self.name[self.suffix] = b'1';
    }

    /// The name as a path. It came from a UTF-8 command and the counter only
    /// writes ASCII digits, so it stays UTF-8.
    fn path(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(String::from_utf8_lossy(&self.name).into_owned())
    }
}

/// `TraceFileWrapData`.
struct Wrap {
    cur: FileName,
    /// The next file to delete.
    del: FileName,
    size: u32,
    /// Moves left before old files are deleted.
    cnt: u32,
    time: u32,
    /// Bytes written to the current file. Wider than the frame header's 32 bits so a
    /// long run of frames cannot wrap it back under `size`.
    len: u64,
}

struct Inner {
    /// `None` once a move to the next file failed to open it, or the port closed.
    file: Option<File>,
    buf: Vec<u8>,
    wrap: Option<Wrap>,
    closed: bool,
    /// Deferred POSIX failure reason atom recorded when async port-close handoff
    /// cannot spawn a helper thread.
    failed_reason: Option<u32>,
}

impl Inner {
    /// `my_write`: buffers `bytes`, writing the buffer out whenever it fills.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if BUFFER_SIZE - self.buf.len() >= bytes.len() {
            self.buf.extend_from_slice(bytes);
            return Ok(());
        }
        let fits = BUFFER_SIZE - self.buf.len();
        self.buf.extend_from_slice(&bytes[..fits]);
        self.write_out()?;
        let rest = &bytes[fits..];
        if rest.len() >= BUFFER_SIZE {
            return self.file_mut()?.write_all(rest);
        }
        self.buf.extend_from_slice(rest);
        Ok(())
    }

    /// `my_flush`.
    fn write_out(&mut self) -> io::Result<()> {
        let buf = std::mem::take(&mut self.buf);
        let result = self.file_mut()?.write_all(&buf);
        self.buf = buf;
        self.buf.clear();
        result
    }

    fn file_mut(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::from_raw_os_error(9))
    }

    /// `trace_file_output`: one frame, then a move to the next file once a
    /// size-limited log reaches its size.
    fn output(&mut self, term: &[u8]) -> io::Result<()> {
        // The frame's size field is 32 bits: a longer term is refused, not truncated.
        let size =
            u32::try_from(term.len()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        let mut header = [0u8; 5];
        header[1..].copy_from_slice(&size.to_be_bytes());
        self.write(&header)?;
        self.write(term)?;
        if let Some(wrap) = self.wrap.as_mut() {
            wrap.len = wrap
                .len
                .saturating_add(header.len() as u64 + term.len() as u64);
            if wrap.time == 0 && wrap.len >= u64::from(wrap.size) {
                self.next_file()?;
            }
        }
        Ok(())
    }

    /// `wrap_file`: closes the current file, deletes the oldest once `Cnt`
    /// moves have passed, and opens the next.
    fn next_file(&mut self) -> io::Result<()> {
        let flushed = self.write_out();
        self.file = None;
        flushed?;
        let Some(wrap) = self.wrap.as_mut() else {
            return Ok(());
        };
        wrap.len = 0;
        wrap.cnt = wrap.cnt.saturating_sub(1);
        if wrap.cnt == 0 {
            let _ = std::fs::remove_file(wrap.del.path());
            wrap.del.advance();
        }
        wrap.cur.advance();
        self.file = Some(create(&wrap.cur.path())?);
        Ok(())
    }
}

/// `open(Path, O_WRONLY | O_TRUNC | O_CREAT, 0777)`, for a regular file only.
/// The port opens in the calling process's turn, so an existing special file
/// is refused with `EINVAL` rather than let a FIFO block a scheduler thread;
/// OTP opens it.
fn create(path: &std::path::Path) -> io::Result<File> {
    const EINVAL: i32 = 22;
    let special = || io::Error::from_raw_os_error(EINVAL);
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(special()),
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o777);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(special());
    }
    Ok(file)
}

/// Ends the port from the driver's own thread (`driver_failure_posix`).
struct Failer {
    port: RawWord,
    table: Weak<PortTable>,
    host: Weak<dyn IoTrapHost + Send + Sync>,
}

struct Shared {
    inner: Mutex<Inner>,
    /// Wakes the timer thread when the port closes.
    stop: Condvar,
    atoms: Arc<AtomTable>,
    failer: OnceLock<Failer>,
}

impl Shared {
    fn reason(&self, err: &io::Error) -> u32 {
        self.atoms
            .intern(err.raw_os_error().and_then(errno_name).unwrap_or("eio"))
    }

    fn mark_failed(&self, reason: u32) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        inner.file = None;
        inner.failed_reason = Some(reason);
        drop(inner);
        self.stop.notify_all();
    }

    /// Ends the port with `err`'s POSIX name, off the current call stack: the
    /// table may hold the port's lock while it calls the driver.
    fn fail(self: &Arc<Self>, err: &io::Error) {
        self.fail_with_spawn(err, |task| {
            std::thread::Builder::new()
                .name("dreamvm-trace-file-fail".into())
                .spawn(task)
                .map(|_| ())
        });
    }

    fn fail_with_spawn<S>(self: &Arc<Self>, err: &io::Error, spawn: S)
    where
        S: FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
    {
        let reason = self.reason(err);
        let Some(failer) = self.failer.get() else {
            self.mark_failed(reason);
            return;
        };
        let (port, table, host) = (failer.port, failer.table.clone(), failer.host.clone());
        let shared = Arc::clone(self);
        let spawn_result = spawn(Box::new(move || {
            if let (Some(table), Some(host)) = (table.upgrade(), host.upgrade()) {
                let _ = table.close_port_now(
                    port,
                    &DetachedTerm::immediate(RawWord::atom(reason)),
                    host.as_ref(),
                );
            } else {
                shared.mark_failed(reason);
            }
        }));
        if spawn_result.is_err() {
            self.mark_failed(reason);
        }
    }
}

impl Shared {
    /// `trace_file_stop`: writes out the buffer, closes the file and wakes the timer.
    fn shut_down(&self) {
        let mut inner = lock(&self.inner);
        if !inner.closed {
            let _ = inner.write_out();
        }
        inner.closed = true;
        inner.file = None;
        self.stop.notify_all();
    }
}

/// Shuts the port's state down when the last clone of its driver goes away, so a
/// driver dropped without a `close` (a port the table refused to open) does not
/// leave its timer thread and file behind.
struct CloseOnLastDrop(Arc<Shared>);

impl Drop for CloseOnLastDrop {
    fn drop(&mut self) {
        self.0.shut_down();
    }
}

/// The `trace_file_drv` port driver. A clone shares the port's state, so the
/// host can [`attach`](Self::attach) the port after boxing the driver.
#[derive(Clone)]
pub struct TraceFileDriver {
    shared: Arc<Shared>,
    /// Shared by every clone; its drop is the last clone's drop.
    _owner: Arc<CloseOnLastDrop>,
}

/// Scans `"trace_file_drv %n w %u %u %u %u %n"` as `sscanf` does, returning
/// where it stopped and the four numbers when all were read.
fn scan_start(bytes: &[u8]) -> Option<(usize, Option<[u32; 4]>)> {
    let name = b"trace_file_drv";
    if !bytes.starts_with(name) {
        return None;
    }
    let skip_space = |mut i: usize| {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    let after_name = skip_space(name.len());
    let mut i = after_name;
    if bytes.get(i) != Some(&b'w') {
        return Some((after_name, None));
    }
    i = skip_space(i + 1);
    let mut numbers = [0u32; 4];
    for (k, slot) in numbers.iter_mut().enumerate() {
        i = skip_space(i);
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            // Fewer than four conversions: `n` is 1 to 3, or 0 for none.
            return if k == 0 {
                Some((after_name, None))
            } else {
                None
            };
        }
        *slot = bytes[start..i].iter().fold(0u32, |acc, &d| {
            acc.wrapping_mul(10).wrapping_add(u32::from(d - b'0'))
        });
    }
    Some((skip_space(i), Some(numbers)))
}

impl TraceFileDriver {
    /// `trace_file_start`: parses `command` and opens the first file.
    ///
    /// # Errors
    /// [`TraceFileStartError::BadArg`] for a command the driver rejects, and
    /// [`TraceFileStartError::Io`] when the file cannot be opened.
    pub fn start(command: &[u8], atoms: Arc<AtomTable>) -> Result<Self, TraceFileStartError> {
        let (at, numbers) = scan_start(command).ok_or(TraceFileStartError::BadArg)?;
        if at <= b"trace_file_drv".len() {
            return Err(TraceFileStartError::BadArg);
        }
        let rest = command[at..].trim_ascii_start();
        let name = rest
            .strip_prefix(b"n ")
            .ok_or(TraceFileStartError::BadArg)?;
        let tail = numbers.map_or(0, |[_, _, _, tail]| tail as usize);
        if tail >= name.len() {
            return Err(TraceFileStartError::BadArg);
        }
        let wrap = match numbers {
            Some([size, cnt, time, tail]) => {
                let digits = cnt.checked_ilog10().unwrap_or(0) as usize + 1;
                if name.len() + digits >= MAX_PATH_LEN {
                    return Err(TraceFileStartError::Io(io::Error::from_raw_os_error(
                        ENAMETOOLONG,
                    )));
                }
                let mut cur = FileName {
                    name: name.to_vec(),
                    suffix: tail as usize,
                    tail: tail as usize,
                    cnt,
                    n: cnt,
                };
                cur.advance();
                Some(Wrap {
                    del: cur.clone(),
                    cur,
                    size,
                    cnt,
                    time,
                    len: 0,
                })
            }
            None if name.len() >= MAX_PATH_LEN => {
                return Err(TraceFileStartError::Io(io::Error::from_raw_os_error(
                    ENAMETOOLONG,
                )));
            }
            None => None,
        };
        let path = wrap.as_ref().map_or_else(
            || {
                FileName {
                    name: name.to_vec(),
                    suffix: 0,
                    tail: 0,
                    cnt: 0,
                    n: 0,
                }
                .path()
            },
            |w| w.cur.path(),
        );
        let file = create(&path).map_err(TraceFileStartError::Io)?;
        let time = wrap.as_ref().map_or(0, |w| w.time);
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                file: Some(file),
                buf: Vec::with_capacity(BUFFER_SIZE),
                wrap,
                closed: false,
                failed_reason: None,
            }),
            stop: Condvar::new(),
            atoms,
            failer: OnceLock::new(),
        });
        let owner = Arc::new(CloseOnLastDrop(Arc::clone(&shared)));
        if time > 0 {
            let timer = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("dream-trace-file".to_owned())
                .spawn(move || run_timer(&timer, Duration::from_millis(u64::from(time))))
                .map_err(TraceFileStartError::Io)?;
        }
        Ok(Self {
            shared,
            _owner: owner,
        })
    }

    /// Lets the driver end `port` itself when a timed move to the next file
    /// or a flush fails. Called once the table has opened the port.
    pub fn attach(
        &self,
        port: RawWord,
        table: Weak<PortTable>,
        host: Weak<dyn IoTrapHost + Send + Sync>,
    ) {
        let _ = self.shared.failer.set(Failer { port, table, host });
    }
}

/// `driver_set_timer` and `trace_file_timeout`: moves to the next file every
/// `period` until the port closes, which the driver's last owner also does.
fn run_timer(shared: &Arc<Shared>, period: Duration) {
    loop {
        let inner = lock(&shared.inner);
        let (mut inner, _) = shared
            .stop
            .wait_timeout_while(inner, period, |i| !i.closed)
            .unwrap_or_else(PoisonError::into_inner);
        if inner.closed {
            return;
        }
        if let Err(err) = inner.next_file() {
            inner.closed = true;
            drop(inner);
            shared.fail(&err);
            return;
        }
    }
}

impl PortDriver for TraceFileDriver {
    fn driver_name(&self) -> &'static str {
        "trace_file_drv"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        let mut inner = lock(&self.shared.inner);
        if inner.closed {
            return SyncWriteOutcome::Closed(inner.failed_reason.unwrap_or(0));
        }
        match inner.output(data) {
            Ok(()) => SyncWriteOutcome::Completed,
            Err(err) => {
                let reason = self.shared.reason(&err);
                inner.closed = true;
                inner.file = None;
                inner.failed_reason = Some(reason);
                drop(inner);
                self.shared.stop.notify_all();
                SyncWriteOutcome::Closed(reason)
            }
        }
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        if command != CONTROL_FLUSH {
            return Err(ATOM_BADARG);
        }
        let mut inner = lock(&self.shared.inner);
        if !inner.closed
            && let Err(err) = inner.write_out()
        {
            // The reply is still `[0]`; the port then fails.
            inner.closed = true;
            drop(inner);
            self.shared.fail(&err);
        }
        Ok(vec![0])
    }

    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(ATOM_BADARG)
    }

    /// `trace_file_stop`: writes out the buffer and closes the file.
    fn close(&self) {
        self.shared.shut_down();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_command_scans_like_sscanf() {
        assert_eq!(scan_start(b"trace_file_drv n /t"), Some((15, None)));
        assert_eq!(
            scan_start(b"trace_file_drv w 100 3 0 5 n /t"),
            Some((27, Some([100, 3, 0, 5])))
        );
        assert_eq!(scan_start(b"trace_file_drv w 100 3 n /t"), None);
        assert_eq!(scan_start(b"trace_file_drvn /t"), Some((14, None)));
        assert_eq!(scan_start(b"other n /t"), None);
    }

    #[test]
    fn size_wrap_rotates_retains_the_ring_and_deletes_the_oldest() {
        let dir = std::env::temp_dir().join(format!("dream-trace-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = format!("{}/t.log", dir.display());
        let tail = base.len() - ".log".len();
        let command = format!("trace_file_drv w 20 2 0 {tail} n {base}");
        let driver =
            TraceFileDriver::start(command.as_bytes(), Arc::new(AtomTable::with_bootstrap()))
                .unwrap();
        let file = |n: u32| dir.join(format!("t{n}.log"));
        let len = |n: u32| std::fs::metadata(file(n)).map(|m| m.len()).ok();
        // Each 15-byte term is a 20-byte frame, which fills the file and moves on.
        assert!(matches!(
            driver.try_write_now(&[7; 15]),
            SyncWriteOutcome::Completed
        ));
        assert_eq!((len(0), len(1)), (Some(20), Some(0)));
        assert!(matches!(
            driver.try_write_now(&[7; 15]),
            SyncWriteOutcome::Completed
        ));
        // From the second move on, each move deletes the oldest file, so `Cnt`
        // files remain, and the counter comes back round to 0.
        assert_eq!((len(0), len(1), len(2)), (None, Some(20), Some(0)));
        assert!(matches!(
            driver.try_write_now(&[7; 15]),
            SyncWriteOutcome::Completed
        ));
        assert_eq!((len(0), len(1), len(2)), (Some(0), None, Some(20)));
        // A short frame stays buffered until a flush.
        assert!(matches!(
            driver.try_write_now(&[7; 3]),
            SyncWriteOutcome::Completed
        ));
        assert_eq!(len(0), Some(0));
        assert_eq!(driver.control(CONTROL_FLUSH, &[]), Ok(vec![0]));
        assert_eq!(len(0), Some(8));
        driver.close();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrap_names_count_through_the_counter_and_back() {
        let mut name = FileName {
            name: b"/t/log.trace".to_vec(),
            suffix: 6,
            tail: 6,
            cnt: 10,
            n: 10,
        };
        let mut seen = Vec::new();
        for _ in 0..13 {
            name.advance();
            seen.push(String::from_utf8(name.name.clone()).unwrap());
        }
        assert_eq!(seen[0], "/t/log0.trace");
        assert_eq!(seen[9], "/t/log9.trace");
        assert_eq!(seen[10], "/t/log10.trace");
        assert_eq!(seen[11], "/t/log0.trace");
        assert_eq!(seen[12], "/t/log1.trace");
    }

    #[test]
    fn fail_handoff_records_deferred_failure_when_thread_spawn_fails() {
        let dir = std::env::temp_dir().join(format!(
            "dream-trace-file-fail-spawn-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.log");
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let command = format!("trace_file_drv n {}", path.display());
        let driver = TraceFileDriver::start(command.as_bytes(), Arc::clone(&atoms)).unwrap();
        let _ = driver.shared.failer.set(Failer {
            port: RawWord::port(1, 0),
            table: Weak::new(),
            host: Weak::<dreamvm_core_actor::io_port_driver::DirectoryIoTrapHost>::new(),
        });

        let err = io::Error::from_raw_os_error(libc::ENOSPC);
        let expected_reason = driver.shared.reason(&err);
        driver
            .shared
            .fail_with_spawn(&err, |_| Err(io::Error::other("thread limit")));

        {
            let inner = lock(&driver.shared.inner);
            assert!(inner.closed);
            assert!(inner.file.is_none());
            assert_eq!(inner.failed_reason, Some(expected_reason));
        }
        assert!(matches!(
            driver.try_write_now(b"hello"),
            SyncWriteOutcome::Closed(r) if r == expected_reason
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fail_without_attached_failer_marks_driver_failed_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "dream-trace-file-fail-unattached-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.log");
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let command = format!("trace_file_drv n {}", path.display());
        let driver = TraceFileDriver::start(command.as_bytes(), Arc::clone(&atoms)).unwrap();

        let err = io::Error::from_raw_os_error(libc::EIO);
        let expected_reason = driver.shared.reason(&err);
        driver.shared.fail(&err);

        {
            let inner = lock(&driver.shared.inner);
            assert!(inner.closed);
            assert!(inner.file.is_none());
            assert_eq!(inner.failed_reason, Some(expected_reason));
        }
        assert!(matches!(
            driver.try_write_now(b"after-fail"),
            SyncWriteOutcome::Closed(r) if r == expected_reason
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The size of the current file counts past 32 bits instead of wrapping back under
    /// the log's size, so a log whose size is near the 32-bit limit still rotates.
    #[test]
    fn wrap_length_does_not_wrap_back_under_the_size() {
        let dir = tempfile::tempdir().unwrap();
        let base = format!("{}/t.log", dir.path().display());
        let tail = base.len() - ".log".len();
        let command = format!("trace_file_drv w {} 2 0 {tail} n {base}", u32::MAX);
        let driver =
            TraceFileDriver::start(command.as_bytes(), Arc::new(AtomTable::with_bootstrap()))
                .unwrap();
        lock(&driver.shared.inner).wrap.as_mut().unwrap().len = u64::from(u32::MAX) - 3;

        // A 20-byte frame crosses 2^32; a wrapped count would be 17, short of the size.
        assert!(matches!(
            driver.try_write_now(&[7; 15]),
            SyncWriteOutcome::Completed
        ));
        assert!(
            dir.path().join("t1.log").exists(),
            "the log moved to its next file"
        );
        driver.close();
    }

    /// A log whose last driver clone is dropped without a `close` (a port the table
    /// refused) shuts itself down, so its timer thread ends and its state is freed.
    #[test]
    fn dropping_the_last_clone_stops_the_timer() {
        let dir = tempfile::tempdir().unwrap();
        let base = format!("{}/t.log", dir.path().display());
        let tail = base.len() - ".log".len();
        let command = format!("trace_file_drv w 1000000 2 20 {tail} n {base}");
        let driver =
            TraceFileDriver::start(command.as_bytes(), Arc::new(AtomTable::with_bootstrap()))
                .unwrap();
        let state = Arc::downgrade(&driver.shared);
        let clone = driver.clone();
        drop(driver);
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !lock(&clone.shared.inner).closed,
            "a clone keeps the log open"
        );

        drop(clone);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while state.upgrade().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the timer still holds the log"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
