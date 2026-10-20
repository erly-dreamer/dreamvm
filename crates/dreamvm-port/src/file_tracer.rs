//! OTP trace-file output under the original Port owner, supporting both
//! non-wrapping and size/timer-wrapping modes.
//!
//! `trace_file_drv.c::trace_file_output` writes a zero tag, a big-endian
//! payload length, and the exact external term. Regular-file writes complete
//! under the serialized driver callback, so flush and close cannot overtake
//! an admitted output. Flush means kernel write visibility, not fsync.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// Decoded specification for a trace file driver.
#[derive(Clone, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum TraceFileSpec {
    /// Single unrotated file at the given path.
    Nowrap(String),
    /// Size or timer limited wrapping file ring.
    Wrap {
        prefix: String,
        suffix: String,
        wrap_size: u64,
        wrap_cnt: u32,
        wrap_time: u64,
    },
}

fn open_file(path: &str) -> io::Result<File> {
    // This selected driver supports regular files. Refuse existing special
    // files before opening them, rather than blocking a scheduler on a FIFO.
    match std::fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o777);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    Ok(file)
}

/// Calculate number of digits needed for the filename counter, matching OTP `digits()`.
fn digits(n: u32) -> usize {
    let mut i = 1;
    let mut m = 10u32;
    while n >= m {
        i += 1;
        match m.checked_mul(10) {
            Some(next) => m = next,
            None => break,
        }
    }
    i
}

#[derive(Debug)]
struct WrapState {
    prefix: String,
    suffix: String,
    wrap_size: u64,
    wrap_cnt: u32,
    wrap_time: u64,
    cur_len: u64,
    remaining_before_unlink: u32,
    del_seq: u32,
    cur_seq: u32,
}

impl WrapState {
    fn rotate(&mut self, file: &mut Option<File>) -> io::Result<()> {
        file.take();
        self.cur_len = 0;

        // Count down before starting to remove old files, matching OTP wrap_file().
        if self.remaining_before_unlink > 0 {
            self.remaining_before_unlink -= 1;
        }
        if self.remaining_before_unlink == 0 {
            let del_path = format!("{}{}{}", self.prefix, self.del_seq, self.suffix);
            let _ = std::fs::remove_file(del_path);
            self.del_seq = if self.del_seq >= self.wrap_cnt {
                0
            } else {
                self.del_seq + 1
            };
        }
        self.cur_seq = if self.cur_seq >= self.wrap_cnt {
            0
        } else {
            self.cur_seq + 1
        };
        let cur_path = format!("{}{}{}", self.prefix, self.cur_seq, self.suffix);
        let new_file = open_file(&cur_path)?;
        *file = Some(new_file);
        Ok(())
    }
}

pub(crate) struct FileTracerInner {
    file: Option<File>,
    wrap: Option<WrapState>,
}

impl FileTracerInner {
    pub(crate) fn is_live(&self) -> bool {
        self.file.is_some()
    }

    pub(crate) fn retire(&mut self) {
        self.file.take();
    }

    fn write(&mut self, payload: &[u8]) -> io::Result<bool> {
        let Some(file) = self.file.as_mut() else {
            return Ok(false);
        };
        let length = u32::try_from(payload.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut header = [0; 5];
        header[1..].copy_from_slice(&length.to_be_bytes());
        let result = file
            .write_all(&header)
            .and_then(|()| file.write_all(payload));
        if let Err(err) = result {
            // A partial frame is irreversible. Retire this descriptor once;
            // the owning Port publishes its original driver failure, never
            // retries the frame or admits subsequent output.
            self.file.take();
            return Err(err);
        }
        if let Some(wrap) = &mut self.wrap {
            wrap.cur_len = wrap.cur_len.saturating_add(5 + payload.len() as u64);
            if wrap.wrap_time == 0
                && wrap.cur_len >= wrap.wrap_size
                && let Err(err) = wrap.rotate(&mut self.file)
            {
                self.file.take();
                return Err(err);
            }
        }
        Ok(true)
    }

    pub(crate) fn rotate(&mut self) -> io::Result<()> {
        if let Some(wrap) = &mut self.wrap
            && let Err(err) = wrap.rotate(&mut self.file)
        {
            self.file.take();
            return Err(err);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct FileTracer {
    inner: Arc<Mutex<FileTracerInner>>,
}

impl FileTracer {
    pub(crate) fn open(spec: &TraceFileSpec) -> io::Result<Self> {
        match spec {
            TraceFileSpec::Nowrap(path) => {
                let file = open_file(path)?;
                Ok(Self {
                    inner: Arc::new(Mutex::new(FileTracerInner {
                        file: Some(file),
                        wrap: None,
                    })),
                })
            }
            TraceFileSpec::Wrap {
                prefix,
                suffix,
                wrap_size,
                wrap_cnt,
                wrap_time,
            } => {
                let wrap_cnt = *wrap_cnt;
                let d = digits(wrap_cnt);
                if prefix.len() + suffix.len() + d >= 1024 {
                    #[cfg(unix)]
                    return Err(io::Error::from_raw_os_error(
                        rustix::io::Errno::NAMETOOLONG.raw_os_error(),
                    ));
                    #[cfg(not(unix))]
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "path too long"));
                }
                let initial_path = format!("{}{}{}", prefix, 0, suffix);
                let file = open_file(&initial_path)?;
                let wrap = WrapState {
                    prefix: prefix.clone(),
                    suffix: suffix.clone(),
                    wrap_size: *wrap_size,
                    wrap_cnt,
                    wrap_time: *wrap_time,
                    cur_len: 0,
                    remaining_before_unlink: wrap_cnt,
                    del_seq: 0,
                    cur_seq: 0,
                };
                Ok(Self {
                    inner: Arc::new(Mutex::new(FileTracerInner {
                        file: Some(file),
                        wrap: Some(wrap),
                    })),
                })
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn read_only_for_test(path: &std::path::Path) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FileTracerInner {
                file: Some(File::open(path).expect("real read-only file descriptor")),
                wrap: None,
            })),
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.inner.lock().is_ok_and(|guard| guard.is_live())
    }

    pub(crate) fn write(&mut self, payload: &[u8]) -> io::Result<bool> {
        let mut guard = self.inner.lock().unwrap();
        guard.write(payload)
    }

    pub(crate) fn clone_inner(&self) -> Arc<Mutex<FileTracerInner>> {
        Arc::clone(&self.inner)
    }
}

/// Parse command string passed to `trace_file_drv`, matching OTP `trace_file_start`.
pub(crate) fn parse_trace_file_drv_command(command: &str) -> Option<TraceFileSpec> {
    let rest = command.strip_prefix("trace_file_drv")?;
    let rest = rest.strip_prefix(' ')?;
    let mut cursor = rest.trim_start();
    if let Some(after_w) = cursor.strip_prefix('w') {
        let after_w = after_w.strip_prefix(' ')?;
        cursor = after_w.trim_start();

        fn take_number<T: std::str::FromStr>(cursor: &mut &str) -> Option<T> {
            let s = cursor.trim_start();
            let end = s.find(|c: char| c.is_whitespace()).unwrap_or(s.len());
            let (num_str, rest) = s.split_at(end);
            let val = num_str.parse().ok()?;
            *cursor = rest;
            Some(val)
        }

        let wrap_size: u64 = take_number(&mut cursor)?;
        let wrap_cnt: u32 = take_number(&mut cursor)?;
        let wrap_time: u64 = take_number(&mut cursor)?;
        let tail_index: usize = take_number(&mut cursor)?;

        cursor = cursor.trim_start();
        let after_n = cursor.strip_prefix('n')?;
        let filename = after_n.strip_prefix(' ')?;
        if filename.is_empty() || filename.contains('\0') {
            return None;
        }
        if tail_index >= filename.len() || !filename.is_char_boundary(tail_index) {
            return None;
        }
        let prefix = filename[..tail_index].to_owned();
        let suffix = filename[tail_index..].to_owned();
        Some(TraceFileSpec::Wrap {
            prefix,
            suffix,
            wrap_size,
            wrap_cnt,
            wrap_time,
        })
    } else {
        let after_n = cursor.strip_prefix('n')?;
        let filename = after_n.strip_prefix(' ')?;
        if filename.is_empty() || filename.contains('\0') {
            return None;
        }
        Some(TraceFileSpec::Nowrap(filename.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_nowrap_command() {
        let spec = parse_trace_file_drv_command("trace_file_drv n /tmp/my_trace.trace").unwrap();
        assert_eq!(
            spec,
            TraceFileSpec::Nowrap("/tmp/my_trace.trace".to_owned())
        );

        let spec2 =
            parse_trace_file_drv_command("trace_file_drv   n   /path with spaces/log").unwrap();
        assert_eq!(
            spec2,
            TraceFileSpec::Nowrap("  /path with spaces/log".to_owned())
        );

        assert!(parse_trace_file_drv_command("trace_file_drv n ").is_none());
        assert!(parse_trace_file_drv_command("trace_file_drv").is_none());
        assert!(parse_trace_file_drv_command("trace_file_drv x /tmp/a").is_none());
    }

    #[test]
    fn test_parse_wrap_command() {
        let spec =
            parse_trace_file_drv_command("trace_file_drv w 131072 8 0 13 n /tmp/my_trace.trace")
                .unwrap();
        assert_eq!(
            spec,
            TraceFileSpec::Wrap {
                prefix: "/tmp/my_trace".to_owned(),
                suffix: ".trace".to_owned(),
                wrap_size: 131072,
                wrap_cnt: 8,
                wrap_time: 0,
            }
        );

        let spec_time =
            parse_trace_file_drv_command("trace_file_drv w 0 4 1000 9 n /tmp/wrap.trace").unwrap();
        assert_eq!(
            spec_time,
            TraceFileSpec::Wrap {
                prefix: "/tmp/wrap".to_owned(),
                suffix: ".trace".to_owned(),
                wrap_size: 0,
                wrap_cnt: 4,
                wrap_time: 1000,
            }
        );

        // Invalid cases
        assert!(parse_trace_file_drv_command("trace_file_drv w 100 4 0 n /tmp/a").is_none());
        assert!(parse_trace_file_drv_command("trace_file_drv w 100 4 0 50 n /tmp/short").is_none());
        assert!(parse_trace_file_drv_command("trace_file_drv w 100 4 0 4 n ").is_none());
    }

    #[test]
    fn test_wrap_size_rotation_and_ring_retention() {
        let temp_dir =
            std::env::temp_dir().join(format!("dream-trace-wrap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let prefix = temp_dir.join("trace_").to_str().unwrap().to_owned();
        let suffix = ".bin".to_owned();

        // wrap_size = 20 bytes, wrap_cnt = 3, wrap_time = 0
        let spec = TraceFileSpec::Wrap {
            prefix: prefix.clone(),
            suffix: suffix.clone(),
            wrap_size: 20,
            wrap_cnt: 3,
            wrap_time: 0,
        };

        let mut tracer = FileTracer::open(&spec).unwrap();
        assert!(tracer.is_live());

        let file0 = format!("{}0{}", prefix, suffix);
        let file1 = format!("{}1{}", prefix, suffix);
        let file2 = format!("{}2{}", prefix, suffix);
        let file3 = format!("{}3{}", prefix, suffix);

        // Initially file0 exists and is empty
        assert!(std::path::Path::new(&file0).exists());
        assert_eq!(std::fs::metadata(&file0).unwrap().len(), 0);
        assert!(!std::path::Path::new(&file1).exists());

        // Write 10 bytes payload (frame total: 5 header + 10 payload = 15 bytes)
        // 15 < 20, no rotation yet
        assert!(tracer.write(&[1; 10]).unwrap());
        assert_eq!(std::fs::metadata(&file0).unwrap().len(), 15);
        assert!(!std::path::Path::new(&file1).exists());

        // Write 5 bytes payload (frame total: 5 + 5 = 10 bytes)
        // 15 + 10 = 25 >= 20. Triggers rotation after writing frame to file0!
        assert!(tracer.write(&[2; 5]).unwrap());
        assert_eq!(std::fs::metadata(&file0).unwrap().len(), 25);
        // file1 has now been opened empty!
        assert!(std::path::Path::new(&file1).exists());
        assert_eq!(std::fs::metadata(&file1).unwrap().len(), 0);

        // Write 15 bytes to file1 (frame total: 5 + 15 = 20 >= 20).
        // Triggers rotation to file2!
        assert!(tracer.write(&[3; 15]).unwrap());
        assert_eq!(std::fs::metadata(&file1).unwrap().len(), 20);
        assert!(std::path::Path::new(&file2).exists());
        assert_eq!(std::fs::metadata(&file2).unwrap().len(), 0);

        // Write 15 bytes to file2 (frame total: 20 >= 20).
        // remaining_before_unlink reached 0!
        // file0 is unlinked! file3 is opened!
        assert!(tracer.write(&[4; 15]).unwrap());
        assert_eq!(std::fs::metadata(&file2).unwrap().len(), 20);
        assert!(
            !std::path::Path::new(&file0).exists(),
            "file0 must be unlinked"
        );
        assert!(std::path::Path::new(&file1).exists());
        assert!(std::path::Path::new(&file2).exists());
        assert!(std::path::Path::new(&file3).exists());
        assert_eq!(std::fs::metadata(&file3).unwrap().len(), 0);

        // Write 15 bytes to file3 (frame total: 20 >= 20).
        // file1 is unlinked! cur_seq wraps around to 0! file0 is opened!
        assert!(tracer.write(&[5; 15]).unwrap());
        assert_eq!(std::fs::metadata(&file3).unwrap().len(), 20);
        assert!(
            !std::path::Path::new(&file1).exists(),
            "file1 must be unlinked"
        );
        assert!(std::path::Path::new(&file2).exists());
        assert!(std::path::Path::new(&file3).exists());
        assert!(std::path::Path::new(&file0).exists());
        assert_eq!(std::fs::metadata(&file0).unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_retired_tracer_write_returns_ok_false() {
        let temp_file =
            std::env::temp_dir().join(format!("dream-trace-retire-test-{}", std::process::id()));
        let spec = TraceFileSpec::Nowrap(temp_file.to_str().unwrap().to_owned());
        let mut tracer = FileTracer::open(&spec).unwrap();
        assert!(tracer.write(&[1, 2, 3]).unwrap());
        tracer.clone_inner().lock().unwrap().retire();
        assert!(!tracer.is_live());
        assert!(!tracer.write(&[4, 5, 6]).unwrap());
        let _ = std::fs::remove_file(temp_file);
    }
}
