//! Framing state of the sole installed OS read callback.
//!
//! A prepared step owns fallible output and next-state delta only. It does
//! not mutate the original framing state or consume the completed raw read.

/// Packet framing mode for a port's stdout stream (`{packet, N}` or `{line, L}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PacketMode {
    /// No framing; pass data through as it arrives.
    #[default]
    Raw,
    /// 1-byte big-endian length prefix.
    N1,
    /// 2-byte big-endian length prefix.
    N2,
    /// 4-byte big-endian length prefix.
    N4,
    /// Line mode with a maximum line length (`{line, L}`; bare `line` uses 512).
    Line(usize),
}

/// Framed data unit produced from a port byte stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortMessage {
    /// Raw or length-prefixed packet payload bytes (`{Port, {data, Bytes}}`).
    Data(Vec<u8>),
    /// Line-mode unit carrying line bytes (newline stripped) and `eol`/`noeol`.
    LineData {
        /// Line bytes with trailing `\n` (and `\r\n`) stripped.
        bytes: Vec<u8>,
        /// `true` for a newline-terminated line (`eol`), `false` for `noeol`.
        eol: bool,
    },
    /// End-of-stream marker when `eof` framing completes at terminal read.
    Eof,
}

/// Incremental read-framing state machine for OS port byte streams.
#[derive(Debug)]
pub struct OsReadFraming {
    mode: PacketMode,
    pending: Vec<u8>,
    cr_held: bool,
}

enum FramingDelta {
    Keep { cr_held: bool },
    Clear { cr_held: bool },
    Append { bytes: Vec<u8>, cr_held: bool },
    Replace { pending: Vec<u8>, cr_held: bool },
}

impl FramingDelta {
    fn commit(self, framing: &mut OsReadFraming) {
        match self {
            FramingDelta::Keep { cr_held } => {
                framing.cr_held = cr_held;
            }
            FramingDelta::Clear { cr_held } => {
                framing.pending.clear();
                framing.cr_held = cr_held;
            }
            FramingDelta::Append { bytes, cr_held } => {
                framing.pending.extend_from_slice(&bytes);
                framing.cr_held = cr_held;
            }
            FramingDelta::Replace { pending, cr_held } => {
                framing.pending = pending;
                framing.cr_held = cr_held;
            }
        }
    }
}

/// One fallibly prepared framing step ready to commit onto [`OsReadFraming`].
pub struct PreparedReadStep {
    delta: FramingDelta,
    /// Updated byte cursor into the raw input slice.
    pub cursor: usize,
    /// Framed message produced by this step, if any.
    pub message: Option<PortMessage>,
    /// Number of newly consumed input bytes accounted by this step.
    pub input_bytes: usize,
    /// Whether the current raw slice is completely drained.
    pub complete: bool,
}

impl PreparedReadStep {
    /// Apply the prepared state transition to `framing`.
    pub fn commit(self, framing: &mut OsReadFraming) {
        self.delta.commit(framing);
    }
}

fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    let mut result = Vec::new();
    result.try_reserve_exact(bytes.len()).map_err(|_| ())?;
    result.extend_from_slice(bytes);
    Ok(result)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum StopReason {
    Eol,
    MaxReached,
}

impl OsReadFraming {
    /// Construct a fresh framing state machine in `mode`.
    pub fn new(mode: PacketMode) -> Self {
        Self {
            mode,
            pending: Vec::new(),
            cr_held: false,
        }
    }

    /// Prepare the next framed unit from `raw[cursor..]`.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` on allocation refusal or integer length overflow.
    #[allow(clippy::result_unit_err)]
    pub fn prepare(
        &mut self,
        raw: &[u8],
        cursor: usize,
        terminal: bool,
        started: bool,
    ) -> Result<PreparedReadStep, ()> {
        match self.mode {
            PacketMode::Raw => {
                let input_bytes = raw.len().saturating_sub(cursor);
                let message = if cursor < raw.len() {
                    Some(PortMessage::Data(copy_bytes(&raw[cursor..])?))
                } else {
                    None
                };
                Ok(PreparedReadStep {
                    delta: FramingDelta::Keep { cr_held: false },
                    cursor: raw.len(),
                    message,
                    input_bytes,
                    complete: true,
                })
            }
            PacketMode::N1 | PacketMode::N2 | PacketMode::N4 => {
                let prefix = match self.mode {
                    PacketMode::N1 => 1,
                    PacketMode::N2 => 2,
                    PacketMode::N4 => 4,
                    _ => unreachable!("original packet framing"),
                };
                let mut cursor = cursor;
                let (length, prefix_take) = if self.pending.len() < prefix {
                    let prefix_take =
                        (prefix - self.pending.len()).min(raw.len().saturating_sub(cursor));
                    if self.pending.len() + prefix_take < prefix {
                        cursor += prefix_take;
                        if terminal {
                            return Ok(PreparedReadStep {
                                delta: FramingDelta::Clear { cr_held: false },
                                cursor,
                                message: None,
                                input_bytes: 0,
                                complete: true,
                            });
                        }
                        let bytes = copy_bytes(&raw[cursor - prefix_take..cursor])?;
                        self.pending.try_reserve(bytes.len()).map_err(|_| ())?;
                        return Ok(PreparedReadStep {
                            delta: FramingDelta::Append {
                                bytes,
                                cr_held: false,
                            },
                            cursor,
                            message: None,
                            input_bytes: 0,
                            complete: true,
                        });
                    }
                    let mut length = 0usize;
                    for &byte in &self.pending {
                        length = (length << 8) | usize::from(byte);
                    }
                    for &byte in &raw[cursor..cursor + prefix_take] {
                        length = (length << 8) | usize::from(byte);
                    }
                    cursor += prefix_take;
                    (length, prefix_take)
                } else {
                    let length = self.pending[..prefix]
                        .iter()
                        .fold(0usize, |acc, byte| (acc << 8) | usize::from(*byte));
                    (length, 0)
                };

                let total = prefix.checked_add(length).ok_or(())?;
                let have = self.pending.len() + prefix_take;
                let remaining = total.saturating_sub(have);
                let take = remaining.min(raw.len().saturating_sub(cursor));
                cursor += take;

                if have + take < total {
                    if terminal {
                        return Ok(PreparedReadStep {
                            delta: FramingDelta::Clear { cr_held: false },
                            cursor,
                            message: None,
                            input_bytes: 0,
                            complete: true,
                        });
                    }
                    let append_start = cursor - take - prefix_take;
                    let append_len = prefix_take + take;
                    let bytes = copy_bytes(&raw[append_start..append_start + append_len])?;
                    self.pending.try_reserve(bytes.len()).map_err(|_| ())?;
                    return Ok(PreparedReadStep {
                        delta: FramingDelta::Append {
                            bytes,
                            cr_held: false,
                        },
                        cursor,
                        message: None,
                        input_bytes: 0,
                        complete: true,
                    });
                }

                let mut payload = Vec::new();
                payload.try_reserve_exact(length).map_err(|_| ())?;
                if self.pending.len() > prefix {
                    payload.extend_from_slice(&self.pending[prefix..]);
                }
                payload.extend_from_slice(&raw[cursor - take..cursor]);
                let message = PortMessage::Data(payload);

                Ok(PreparedReadStep {
                    delta: FramingDelta::Clear { cr_held: false },
                    cursor,
                    message: Some(message),
                    input_bytes: length,
                    complete: cursor == raw.len(),
                })
            }
            PacketMode::Line(max) => {
                let input_bytes = if started { 0 } else { raw.len() };
                let mut scan_cursor = cursor;
                let mut scan_cr_held = self.cr_held;
                let mut scan_pending_len = self.pending.len();
                let mut stop_reason = None;

                while scan_cursor < raw.len() {
                    let byte = raw[scan_cursor];
                    if byte == b'\n' {
                        scan_cr_held = false;
                        scan_cursor += 1;
                        stop_reason = Some(StopReason::Eol);
                        break;
                    }
                    if scan_cr_held {
                        if scan_pending_len == max {
                            stop_reason = Some(StopReason::MaxReached);
                            break;
                        }
                        scan_cr_held = false;
                        scan_pending_len += 1;
                    }
                    if byte == b'\r' {
                        scan_cr_held = true;
                        scan_cursor += 1;
                        continue;
                    }
                    if scan_pending_len == max {
                        stop_reason = Some(StopReason::MaxReached);
                        break;
                    }
                    scan_pending_len += 1;
                    scan_cursor += 1;
                }

                match stop_reason {
                    Some(StopReason::Eol) => {
                        let mut bytes = Vec::new();
                        bytes.try_reserve_exact(scan_pending_len).map_err(|_| ())?;
                        bytes.extend_from_slice(&self.pending);
                        let mut c = cursor;
                        let mut cr = self.cr_held;
                        while c < scan_cursor {
                            let b = raw[c];
                            if b == b'\n' {
                                break;
                            }
                            if cr {
                                cr = false;
                                bytes.push(b'\r');
                            }
                            if b == b'\r' {
                                cr = true;
                                c += 1;
                                continue;
                            }
                            bytes.push(b);
                            c += 1;
                        }
                        let message = PortMessage::LineData { bytes, eol: true };
                        Ok(PreparedReadStep {
                            delta: FramingDelta::Clear { cr_held: false },
                            cursor: scan_cursor,
                            message: Some(message),
                            input_bytes,
                            complete: scan_cursor == raw.len(),
                        })
                    }
                    Some(StopReason::MaxReached) => {
                        let mut bytes = Vec::new();
                        bytes.try_reserve_exact(max).map_err(|_| ())?;
                        bytes.extend_from_slice(&self.pending);
                        let mut c = cursor;
                        let mut cr = self.cr_held;
                        while c < scan_cursor {
                            let b = raw[c];
                            if cr {
                                cr = false;
                                bytes.push(b'\r');
                            }
                            if b == b'\r' {
                                cr = true;
                                c += 1;
                                continue;
                            }
                            bytes.push(b);
                            c += 1;
                        }
                        let message = PortMessage::LineData { bytes, eol: false };
                        Ok(PreparedReadStep {
                            delta: FramingDelta::Clear {
                                cr_held: scan_cr_held,
                            },
                            cursor: scan_cursor,
                            message: Some(message),
                            input_bytes,
                            complete: false,
                        })
                    }
                    None => {
                        if terminal {
                            let mut term_pending_len = scan_pending_len;
                            if scan_cr_held {
                                term_pending_len += 1;
                            }
                            if term_pending_len > 0 {
                                let count = max.min(term_pending_len);
                                let mut full_pending = Vec::new();
                                full_pending
                                    .try_reserve_exact(term_pending_len)
                                    .map_err(|_| ())?;
                                full_pending.extend_from_slice(&self.pending);
                                let mut c = cursor;
                                let mut cr = self.cr_held;
                                while c < raw.len() {
                                    let b = raw[c];
                                    if cr {
                                        cr = false;
                                        full_pending.push(b'\r');
                                    }
                                    if b == b'\r' {
                                        cr = true;
                                        c += 1;
                                        continue;
                                    }
                                    full_pending.push(b);
                                    c += 1;
                                }
                                if cr {
                                    full_pending.push(b'\r');
                                }
                                let (remaining, complete) = if count < full_pending.len() {
                                    (copy_bytes(&full_pending[count..])?, false)
                                } else {
                                    (Vec::new(), true)
                                };
                                full_pending.truncate(count);
                                return Ok(PreparedReadStep {
                                    delta: FramingDelta::Replace {
                                        pending: remaining,
                                        cr_held: false,
                                    },
                                    cursor: raw.len(),
                                    message: Some(PortMessage::LineData {
                                        bytes: full_pending,
                                        eol: false,
                                    }),
                                    input_bytes,
                                    complete,
                                });
                            }
                        }

                        if scan_pending_len > self.pending.len() {
                            let add_len = scan_pending_len - self.pending.len();
                            let mut added = Vec::new();
                            added.try_reserve_exact(add_len).map_err(|_| ())?;
                            let mut c = cursor;
                            let mut cr = self.cr_held;
                            while c < raw.len() {
                                let b = raw[c];
                                if cr {
                                    cr = false;
                                    added.push(b'\r');
                                }
                                if b == b'\r' {
                                    cr = true;
                                    c += 1;
                                    continue;
                                }
                                added.push(b);
                                c += 1;
                            }
                            self.pending.try_reserve(added.len()).map_err(|_| ())?;
                            Ok(PreparedReadStep {
                                delta: FramingDelta::Append {
                                    bytes: added,
                                    cr_held: scan_cr_held,
                                },
                                cursor: raw.len(),
                                message: None,
                                input_bytes,
                                complete: true,
                            })
                        } else {
                            Ok(PreparedReadStep {
                                delta: FramingDelta::Keep {
                                    cr_held: scan_cr_held,
                                },
                                cursor: raw.len(),
                                message: None,
                                input_bytes,
                                complete: true,
                            })
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_max_reached_followed_by_cr_and_char() {
        let mut framing = OsReadFraming::new(PacketMode::Line(3));
        let raw = b"ABC\rX\n";
        let step1 = framing.prepare(raw, 0, false, false).unwrap();
        match &step1.message {
            Some(PortMessage::LineData { bytes, eol }) => {
                assert_eq!(bytes, b"ABC");
                assert!(!*eol);
            }
            other => panic!("expected LineData, got {:?}", other),
        }
        assert_eq!(step1.cursor, 4);
        assert!(!step1.complete);
        step1.commit(&mut framing);
        assert!(framing.cr_held);

        let step2 = framing.prepare(raw, 4, false, true).unwrap();
        match &step2.message {
            Some(PortMessage::LineData { bytes, eol }) => {
                assert_eq!(bytes, b"\rX");
                assert!(*eol);
            }
            other => panic!("expected LineData, got {:?}", other),
        }
        assert_eq!(step2.cursor, 6);
        assert!(step2.complete);
        step2.commit(&mut framing);
        assert!(!framing.cr_held);
    }

    #[test]
    fn line_max_initially_pending_followed_by_cr_and_char() {
        let mut framing = OsReadFraming::new(PacketMode::Line(3));
        framing.pending = b"ABC".to_vec();
        let raw = b"\rX\n";
        let step1 = framing.prepare(raw, 0, false, false).unwrap();
        match &step1.message {
            Some(PortMessage::LineData { bytes, eol }) => {
                assert_eq!(bytes, b"ABC");
                assert!(!*eol);
            }
            other => panic!("expected LineData, got {:?}", other),
        }
        assert_eq!(step1.cursor, 1);
        assert!(!step1.complete);
        step1.commit(&mut framing);
        assert!(framing.cr_held);
        assert!(framing.pending.is_empty());

        let step2 = framing.prepare(raw, 1, false, true).unwrap();
        match &step2.message {
            Some(PortMessage::LineData { bytes, eol }) => {
                assert_eq!(bytes, b"\rX");
                assert!(*eol);
            }
            other => panic!("expected LineData, got {:?}", other),
        }
        assert_eq!(step2.cursor, 3);
        assert!(step2.complete);
        step2.commit(&mut framing);
        assert!(!framing.cr_held);
    }
}
