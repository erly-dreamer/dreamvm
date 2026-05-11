//! File / byte entry points.

use std::fs;
use std::path::{Path, PathBuf};

use rizer_trace_events::Frame;

use crate::error::FprofError;
use crate::event::FprofEvent;
use crate::flags::ObservedFlags;
use crate::parse::parse_event;

/// A parsed fprof profile.
#[derive(Debug, Clone)]
pub struct FprofProfile {
    path: PathBuf,
    events: Vec<FprofEvent>,
}

impl FprofProfile {
    /// The file the events were decoded from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The decoded event stream in file order.
    pub fn events(&self) -> &[FprofEvent] {
        &self.events
    }

    /// Consume the profile and yield the owned event stream.
    /// Useful for aggregating engines that want to take ownership of
    /// the `Vec` without cloning what `events()` borrows out.
    pub fn into_events(self) -> Vec<FprofEvent> {
        self.events
    }

    /// Infer which trace-flag categories were active when the recording
    /// was made by walking the decoded event stream.
    ///
    /// This is pure inference: the trace file carries no flag sidecar.
    /// Presence of an event type implies the corresponding flag was on;
    /// absence does not guarantee it was off (the traced code may simply
    /// not have reached the relevant path during the session).
    ///
    /// See [`ObservedFlags`] for per-field documentation.
    pub fn observed_flags(&self) -> ObservedFlags {
        ObservedFlags::from_events(&self.events)
    }
}

/// Open an fprof trace file. Returns a typed [`FprofProfile`].
pub fn open(path: impl AsRef<Path>) -> Result<FprofProfile, FprofError> {
    let path = path.as_ref().to_path_buf();
    let bytes = fs::read(&path).map_err(|source| FprofError::Io {
        path: path.clone(),
        source,
    })?;
    let events = parse(&bytes)?;
    Ok(FprofProfile { path, events })
}

/// Parse fprof trace bytes (sans-io). Same decode path
/// [`open`] uses.
pub fn parse(bytes: &[u8]) -> Result<Vec<FprofEvent>, FprofError> {
    let mut events = Vec::new();
    for (i, frame) in rizer_trace_events::frames(bytes).enumerate() {
        let frame = frame.map_err(|source| FprofError::Framing {
            frame_index: i,
            source: Box::new(source),
        })?;
        match frame {
            Frame::Drop { dropped } => events.push(FprofEvent::Drop { dropped }),
            Frame::Term { payload } => {
                let term =
                    rizer_etf::decode_with_prefix(payload).map_err(|source| FprofError::Etf {
                        frame_index: i,
                        source,
                    })?;
                events.push(parse_event(term, i)?);
            }
        }
    }
    Ok(events)
}
