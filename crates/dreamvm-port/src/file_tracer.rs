//! Non-wrapping OTP trace-file output under the original Port owner.
//!
//! `trace_file_drv.c::trace_file_output` writes a zero tag, a big-endian
//! payload length, and the exact external term. Regular-file writes complete
//! under the serialized driver callback, so flush and close cannot overtake
//! an admitted output. Flush means kernel write visibility, not fsync.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};

pub(crate) struct FileTracer {
    file: Option<File>,
}

impl FileTracer {
    pub(crate) fn open(path: &str) -> io::Result<Self> {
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
        Ok(Self { file: Some(file) })
    }

    #[cfg(test)]
    pub(crate) fn read_only_for_test(path: &std::path::Path) -> Self {
        Self {
            file: Some(File::open(path).expect("real read-only file descriptor")),
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.file.is_some()
    }

    pub(crate) fn write(&mut self, payload: &[u8]) -> io::Result<()> {
        let length = u32::try_from(payload.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let mut header = [0; 5];
        header[1..].copy_from_slice(&length.to_be_bytes());
        let result = file
            .write_all(&header)
            .and_then(|()| file.write_all(payload));
        if result.is_err() {
            // A partial frame is irreversible. Retire this descriptor once;
            // the owning Port publishes its original driver failure, never
            // retries the frame or admits subsequent output.
            self.file.take();
        }
        result
    }
}
