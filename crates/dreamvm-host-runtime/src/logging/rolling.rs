#![forbid(unsafe_code)]
//! Size-based rolling file target for the `tracing` fmt layer.
//!
//! The default file target ([`subscriber`](crate::logging::subscriber)) is an unbounded
//! single file, fine for trace sessions, but a long-lived daemon writing to it
//! forever fills the disk. This module adds an OPTIONAL size cap: when the
//! active file reaches `max_no_bytes`, it is rolled aside (`vm.log` ->
//! `vm.log.1`, the existing `vm.log.1` -> `vm.log.2`, ...) and a fresh active
//! file opened, keeping at most `max_no_files` total files (the oldest beyond
//! the cap is deleted).
//!
//! The knob names follow OTP's `logger_std_h` wrap-log mode (`max_no_bytes`,
//! `max_no_files`), but the counting differs: here `max_no_files` includes the
//! active file and archives start at `.1`, where `logger_std_h` counts only
//! archives and starts at `.0`. Rotation is opt-in: with no rotation
//! configured the plain append target is used, so a trace session's behaviour
//! is unchanged.
//!
//! No `unsafe`. The writer serialises through a `Mutex`: tracing's fmt layer
//! can emit from multiple scheduler threads, and a roll (rename + reopen) must
//! be atomic with respect to the byte accounting.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::fmt::MakeWriter;

/// A size-based rolling file writer.
///
/// Construct with [`RollingFile::new`]; install via [`MakeWriter`] (the type
/// is wrapped in an `Arc` by the subscriber). Each `write` checks the running
/// byte count and rolls before the write that would cross `max_no_bytes`,
/// matching OTP's "roll when the file would exceed the limit" stance.
#[derive(Debug)]
pub struct RollingFile {
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    file: File,
    /// Rotation trigger: bytes written since the last roll or failed roll
    /// attempt, seeded with the active file's length at open. After a failed
    /// roll it restarts at zero while the old file stays in use, so it is not
    /// the physical file length.
    written: u64,
    max_no_bytes: u64,
    /// Total files kept (active + archives). Always `>= 1`.
    max_no_files: u32,
}

impl RollingFile {
    /// Open `path` for size-based rolling.
    ///
    /// `max_no_bytes` is the per-file size cap (must be `> 0`); `max_no_files`
    /// is the total file count kept including the active file (clamped to a
    /// minimum of 1). The active file is opened append-or-create, so a restart
    /// extends the current log rather than truncating it (the same stance as
    /// the non-rolling target and OTP's `[raw,append]` modes); its current
    /// length seeds the byte accounting.
    ///
    /// Archives at or above the cap, left behind by an earlier run with a
    /// larger `max_no_files`, are deleted, as `logger_std_h` does when its
    /// archive count shrinks. Only regular files named `<file>.<N>`, with `N`
    /// written as a plain decimal number, count as this log's archives.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if the path cannot be opened, its length cannot
    /// be read, or its directory cannot be listed, or a stale archive cannot
    /// be deleted, so the caller can surface
    /// a clear failure rather than silently dropping logs.
    pub fn new(path: &Path, max_no_bytes: u64, max_no_files: u32) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let written = file.metadata()?.len();
        let max_no_files = max_no_files.max(1);
        remove_archives_from(path, max_no_files)?;
        Ok(RollingFile {
            inner: Mutex::new(Inner {
                path: path.to_path_buf(),
                file,
                written,
                max_no_bytes: max_no_bytes.max(1),
                max_no_files,
            }),
        })
    }
}

/// Delete every archive of `path` whose suffix is `first` or higher.
fn remove_archives_from(path: &Path, first: u32) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Ok(());
    };
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(suffix) = file_name
            .as_encoded_bytes()
            .strip_prefix(name.as_encoded_bytes())
            .and_then(|rest| rest.strip_prefix(b"."))
            .and_then(|suffix| std::str::from_utf8(suffix).ok())
        else {
            continue;
        };
        let is_archive = suffix
            .parse::<u32>()
            .is_ok_and(|n| n >= first && n.to_string() == suffix);
        if is_archive && entry.file_type()?.is_file() {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

/// Delete `path`. Absence is not an error.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Rename `from` to `to`. A missing `from` is not an error: there is nothing
/// to move.
fn rename_if_present(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

impl Inner {
    /// Roll the active file aside and open a fresh one.
    ///
    /// `vm.log` -> `vm.log.1`, shifting existing archives up and dropping any
    /// beyond `max_no_files - 1` archives. A roll that fails (EMFILE, ENOSPC,
    /// EACCES) must not mute logging or keep eating archives on every later
    /// line: the current handle stays in use and the byte count restarts, so
    /// the next attempt is one cap away. Every step is a delete of the oldest
    /// archive or a rename onto a slot already vacated, and the first failing
    /// step ends the roll, so a failure never overwrites a kept archive.
    ///
    /// If the active path is missing, an earlier roll already moved the file
    /// this writer holds to `vm.log.1` (or an operator moved it away); the
    /// roll then only opens a fresh active file, so the archive still being
    /// written is not shifted or deleted.
    fn roll(&mut self) {
        if self.try_roll().is_err() {
            self.written = 0;
        }
    }

    fn try_roll(&mut self) -> io::Result<()> {
        let archives = self.max_no_files.saturating_sub(1);
        if archives == 0 {
            // Only the active file is kept: truncate-by-reopen (drop the old
            // content rather than archive it).
            self.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            self.written = 0;
            return Ok(());
        }

        match fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?;
                self.written = 0;
                return Ok(());
            }
            Err(error) => return Err(error),
            Ok(_) => {}
        }

        // Drop the oldest archive that would fall off the end.
        remove_if_present(&archive_path(&self.path, archives))?;

        // Shift vm.log.(n-1) -> vm.log.n, down to vm.log.1. A missing archive
        // makes `rename` fail with `ENOENT`, which is the same outcome an
        // existence probe would have produced, so the probe is skipped: the
        // shift runs under the writer's lock and a node configured for many
        // archives paid one `stat` per index for nothing.
        for n in (1..archives).rev() {
            rename_if_present(
                &archive_path(&self.path, n),
                &archive_path(&self.path, n + 1),
            )?;
        }

        // Active file -> vm.log.1, then reopen a fresh active file. An active
        // file that an operator already moved away has nothing to archive.
        rename_if_present(&self.path, &archive_path(&self.path, 1))?;
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.written = 0;
        Ok(())
    }
}

/// `vm.log` + `1` -> `vm.log.1`. Appends the suffix to the full file name so a
/// dotted path (`vm.log`) becomes `vm.log.1`, matching OTP's wrap-file naming.
fn archive_path(base: &Path, n: u32) -> PathBuf {
    let mut name = base.as_os_str().to_os_string();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

impl Inner {
    /// Roll BEFORE a record that would cross the cap, so each file stays at
    /// or below max_no_bytes (except a single line larger than the cap,
    /// which is always written whole).
    fn roll_before_record(&mut self, record_len: usize) {
        if self.written > 0 && self.written + record_len as u64 > self.max_no_bytes {
            self.roll();
        }
    }

    fn write_fragment(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }
}

/// A locked handle to the rolling file, returned by [`MakeWriter`]. Holds the
/// mutex guard for the duration of one event write so byte accounting and a
/// possible roll stay atomic with the write itself.
///
/// The writer is one log record. Only its first `write` may roll the file:
/// the retry of a short write (`write_all`) carries the rest of the same
/// record, which must land in the file that holds its beginning.
pub struct RollingWriter<'a> {
    inner: std::sync::MutexGuard<'a, Inner>,
    started: bool,
}

impl Write for RollingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.started {
            self.started = true;
            self.inner.roll_before_record(buf.len());
        }
        self.inner.write_fragment(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.file.flush()
    }
}

impl<'a> MakeWriter<'a> for RollingFile {
    type Writer = RollingWriter<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        // A poisoned lock means a previous writer panicked mid-write; recover
        // the guard rather than propagate the panic into the logging path
        // (logging must never be the thing that takes down the VM).
        RollingWriter {
            inner: self.inner.lock().unwrap_or_else(|e| e.into_inner()),
            started: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dream-rolling-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mk temp dir");
        dir
    }

    #[test]
    fn rolls_at_the_byte_cap_and_keeps_max_no_files() {
        let dir = temp_dir("cap");
        let path = dir.join("vm.log");
        // Cap = 10 bytes, keep 3 files total (active + .1 + .2).
        let roller = RollingFile::new(&path, 10, 3).expect("open");

        // Each write is 6 bytes ("aaaaa\n"). The first fills the active file to
        // 6; the second would reach 12 > 10, so it rolls first.
        for _ in 0..6 {
            let mut w = roller.make_writer();
            w.write_all(b"aaaaa\n").expect("write");
        }

        // active (vm.log) + vm.log.1 + vm.log.2 exist; vm.log.3 must NOT (capped).
        assert!(path.exists(), "active file must exist");
        assert!(archive_path(&path, 1).exists(), "vm.log.1 must exist");
        assert!(archive_path(&path, 2).exists(), "vm.log.2 must exist");
        assert!(
            !archive_path(&path, 3).exists(),
            "vm.log.3 must NOT exist (capped at max_no_files=3)"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vanished_active_file_is_recreated_without_burning_archives() {
        let dir = temp_dir("vanished");
        let path = dir.join("vm.log");
        let roller = RollingFile::new(&path, 10, 5).expect("open");
        let line = b"aaaaa\n";
        for _ in 0..3 {
            roller.make_writer().write_all(line).expect("write");
        }
        let history = fs::read(archive_path(&path, 1)).expect("vm.log.1 exists");

        // An operator (or `logrotate nocreate`) moves the active file away.
        fs::remove_file(&path).expect("remove active");
        for _ in 0..4 {
            roller
                .make_writer()
                .write_all(line)
                .expect("a missing active file must not mute logging");
        }

        assert!(path.exists(), "active file must be recreated");
        let archived: Vec<_> = (1..5)
            .filter(|n| archive_path(&path, *n).exists())
            .collect();
        assert!(
            archived.len() >= 2,
            "archived history must survive the missing active file; found {archived:?}"
        );
        assert!(
            (1..5).any(|n| fs::read(archive_path(&path, n)).is_ok_and(|b| b == history)),
            "pre-existing archive content must not be destroyed"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_archive_step_keeps_the_newest_archive() {
        let dir = temp_dir("blocked");
        let path = dir.join("vm.log");
        fs::write(archive_path(&path, 1), b"history\n").expect("seed vm.log.1");
        // A non-empty directory where the oldest archive belongs can be
        // neither deleted as a file nor replaced by a rename.
        let blocker = archive_path(&path, 2);
        fs::create_dir(&blocker).expect("mk blocker");
        fs::write(blocker.join("keep"), b"x").expect("fill blocker");

        let roller = RollingFile::new(&path, 10, 3).expect("open");
        for _ in 0..4 {
            roller
                .make_writer()
                .write_all(b"aaaaa\n")
                .expect("a failed roll must not mute logging");
        }

        assert_eq!(
            fs::read(archive_path(&path, 1)).expect("vm.log.1 kept"),
            b"history\n",
            "a roll that cannot shift archives must not overwrite vm.log.1"
        );
        assert!(
            fs::read(&path).is_ok_and(|b| !b.is_empty()),
            "logging continues in the active file"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_with_a_smaller_cap_removes_archives_above_it() {
        let dir = temp_dir("shrink");
        let path = dir.join("vm.log");
        for n in [1, 2, 3, 4, 6] {
            fs::write(archive_path(&path, n), b"old\n").expect("seed archive");
        }
        for unrelated in ["vm.log.05", "vm.log.old", "other.log.9"] {
            fs::write(dir.join(unrelated), b"keep\n").expect("seed unrelated file");
        }
        let _roller = RollingFile::new(&path, 10, 3).expect("open");
        for n in [1, 2] {
            assert!(
                archive_path(&path, n).exists(),
                "vm.log.{n} is within the cap"
            );
        }
        for n in [3, 4, 6] {
            assert!(
                !archive_path(&path, n).exists(),
                "vm.log.{n} is above the cap"
            );
        }
        for unrelated in ["vm.log.05", "vm.log.old", "other.log.9"] {
            assert!(
                dir.join(unrelated).exists(),
                "{unrelated} is not an archive"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_largest_cap_removes_only_the_last_suffix() {
        let dir = temp_dir("maxcap");
        let path = dir.join("vm.log");
        fs::write(archive_path(&path, 1), b"kept\n").expect("seed vm.log.1");
        fs::write(archive_path(&path, u32::MAX), b"old\n").expect("seed last suffix");
        let _roller = RollingFile::new(&path, 10, u32::MAX).expect("open");
        assert!(archive_path(&path, 1).exists());
        assert!(!archive_path(&path, u32::MAX).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_roll_after_a_failed_reopen_keeps_the_file_being_written() {
        let dir = temp_dir("reopen");
        let path = dir.join("vm.log");
        let roller = RollingFile::new(&path, 10, 2).expect("open");
        roller.make_writer().write_all(b"first\n").expect("write");
        // The state a roll leaves when it renamed the active file to
        // `vm.log.1` but could not reopen `vm.log` (for example EMFILE): the
        // writer still holds the file now named `vm.log.1`.
        fs::rename(&path, archive_path(&path, 1)).expect("simulate the rename");
        // This write crosses the cap and retries the roll.
        roller.make_writer().write_all(b"second\n").expect("write");

        assert_eq!(
            fs::read(archive_path(&path, 1)).expect("vm.log.1 kept"),
            b"first\n",
            "the next roll must not delete the archive the writer still held"
        );
        assert_eq!(fs::read(&path).expect("fresh active file"), b"second\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_retried_short_write_stays_in_the_file_holding_the_record_start() {
        let dir = temp_dir("short");
        let path = dir.join("vm.log");
        let roller = RollingFile::new(&path, 10, 3).expect("open");
        roller
            .make_writer()
            .write_all(
                b"aaaaa
",
            )
            .expect("write");

        // The second record arrives as two fragments, as a retried short
        // write does. The second would cross the cap, but the record began
        // below it, so the record must not be split across files.
        let mut w = roller.make_writer();
        w.write_all(b"bb").expect("first fragment");
        w.write_all(
            b"bbbb
",
        )
        .expect("second fragment");
        drop(w);

        assert_eq!(
            fs::read(&path).unwrap(),
            b"aaaaa
bbbbbb
"
        );
        assert!(!archive_path(&path, 1).exists(), "no mid-record roll");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_roll_below_the_cap() {
        let dir = temp_dir("below");
        let path = dir.join("vm.log");
        let roller = RollingFile::new(&path, 1024, 5).expect("open");
        for _ in 0..3 {
            let mut w = roller.make_writer();
            w.write_all(b"line\n").expect("write");
        }
        assert!(path.exists());
        assert!(
            !archive_path(&path, 1).exists(),
            "no archive may appear below the cap"
        );
        let contents = fs::read_to_string(&path).expect("read");
        assert_eq!(contents, "line\nline\nline\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_line_larger_than_the_cap_is_written_whole() {
        let dir = temp_dir("big");
        let path = dir.join("vm.log");
        let roller = RollingFile::new(&path, 4, 3).expect("open");
        let big = b"this single line is much larger than four bytes\n";
        {
            let mut w = roller.make_writer();
            w.write_all(big).expect("write");
        }
        // The active file holds the whole oversized line (never split).
        let contents = fs::read(&path).expect("read");
        assert_eq!(contents, big, "an oversized record must be written whole");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_no_files_one_truncates_in_place() {
        let dir = temp_dir("one");
        let path = dir.join("vm.log");
        // Keep only the active file: a roll truncates rather than archives.
        let roller = RollingFile::new(&path, 8, 1).expect("open");
        for _ in 0..4 {
            let mut w = roller.make_writer();
            w.write_all(b"12345\n").expect("write");
        }
        assert!(
            !archive_path(&path, 1).exists(),
            "max_no_files=1 keeps no archive"
        );
        let len = fs::metadata(&path).expect("meta").len();
        assert!(len <= 8 + 6, "active file stays bounded; got {len}");
        let _ = fs::remove_dir_all(&dir);
    }
}
