//! Framing state of the sole installed OS read callback.
//!
//! A prepared step owns fallible output and next-state storage only. It does
//! not mutate the original framing state or consume the completed raw read.

use crate::{PacketMode, PortMessage};

#[derive(Debug)]
pub(crate) struct OsReadFraming {
    mode: PacketMode,
    pending: Vec<u8>,
    cr_held: bool,
}

pub(crate) struct PreparedReadStep {
    pub(crate) next: OsReadFraming,
    pub(crate) cursor: usize,
    pub(crate) message: Option<PortMessage>,
    pub(crate) input_bytes: usize,
    pub(crate) complete: bool,
}

fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    let mut result = Vec::new();
    result.try_reserve_exact(bytes.len()).map_err(|_| ())?;
    result.extend_from_slice(bytes);
    Ok(result)
}

impl OsReadFraming {
    pub(crate) fn new(mode: PacketMode) -> Self {
        Self {
            mode,
            pending: Vec::new(),
            cr_held: false,
        }
    }

    pub(crate) fn prepare(
        &self,
        raw: &[u8],
        cursor: usize,
        terminal: bool,
        started: bool,
    ) -> Result<PreparedReadStep, ()> {
        let mut next = Self {
            mode: self.mode,
            pending: copy_bytes(&self.pending)?,
            cr_held: self.cr_held,
        };
        let mut cursor = cursor;
        match self.mode {
            PacketMode::Raw => Ok(PreparedReadStep {
                message: if cursor < raw.len() {
                    Some(PortMessage::Data(copy_bytes(&raw[cursor..])?))
                } else {
                    None
                },
                input_bytes: raw.len().saturating_sub(cursor),
                cursor: raw.len(),
                next,
                complete: true,
            }),
            PacketMode::N1 | PacketMode::N2 | PacketMode::N4 => {
                let prefix = match self.mode {
                    PacketMode::N1 => 1,
                    PacketMode::N2 => 2,
                    PacketMode::N4 => 4,
                    _ => unreachable!("original packet framing"),
                };
                next.pending
                    .try_reserve(raw.len().saturating_sub(cursor))
                    .map_err(|_| ())?;
                while next.pending.len() < prefix && cursor < raw.len() {
                    next.pending.push(raw[cursor]);
                    cursor += 1;
                }
                if next.pending.len() < prefix {
                    if terminal {
                        next.pending.clear();
                    }
                    return Ok(PreparedReadStep {
                        next,
                        cursor,
                        message: None,
                        input_bytes: 0,
                        complete: true,
                    });
                }
                let length = next.pending[..prefix]
                    .iter()
                    .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
                let total = prefix.checked_add(length).ok_or(())?;
                let remaining = total.saturating_sub(next.pending.len());
                let take = remaining.min(raw.len().saturating_sub(cursor));
                next.pending.extend_from_slice(&raw[cursor..cursor + take]);
                cursor += take;
                if next.pending.len() < total {
                    if terminal {
                        next.pending.clear();
                    }
                    return Ok(PreparedReadStep {
                        next,
                        cursor,
                        message: None,
                        input_bytes: 0,
                        complete: true,
                    });
                }
                let message = PortMessage::Data(copy_bytes(&next.pending[prefix..])?);
                next.pending.clear();
                Ok(PreparedReadStep {
                    next,
                    cursor,
                    message: Some(message),
                    input_bytes: length,
                    complete: cursor == raw.len(),
                })
            }
            PacketMode::Line(max) => {
                next.pending
                    .try_reserve(raw.len().saturating_sub(cursor).saturating_add(1))
                    .map_err(|_| ())?;
                let input_bytes = if started { 0 } else { raw.len() };
                while cursor < raw.len() {
                    let byte = raw[cursor];
                    if byte == b'\n' {
                        next.cr_held = false;
                        cursor += 1;
                        let message = PortMessage::LineData {
                            bytes: std::mem::take(&mut next.pending),
                            eol: true,
                        };
                        return Ok(PreparedReadStep {
                            next,
                            cursor,
                            message: Some(message),
                            input_bytes,
                            complete: cursor == raw.len(),
                        });
                    }
                    if next.cr_held {
                        if next.pending.len() == max {
                            let message = PortMessage::LineData {
                                bytes: std::mem::take(&mut next.pending),
                                eol: false,
                            };
                            return Ok(PreparedReadStep {
                                next,
                                cursor,
                                message: Some(message),
                                input_bytes,
                                complete: false,
                            });
                        }
                        next.cr_held = false;
                        next.pending.push(b'\r');
                    }
                    if byte == b'\r' {
                        next.cr_held = true;
                        cursor += 1;
                        continue;
                    }
                    if next.pending.len() == max {
                        let message = PortMessage::LineData {
                            bytes: std::mem::take(&mut next.pending),
                            eol: false,
                        };
                        return Ok(PreparedReadStep {
                            next,
                            cursor,
                            message: Some(message),
                            input_bytes,
                            complete: false,
                        });
                    }
                    next.pending.push(byte);
                    cursor += 1;
                }
                if terminal {
                    if next.cr_held {
                        next.cr_held = false;
                        next.pending.push(b'\r');
                    }
                    if !next.pending.is_empty() {
                        let count = max.min(next.pending.len());
                        let bytes = copy_bytes(&next.pending[..count])?;
                        next.pending.drain(..count);
                        let complete = next.pending.is_empty();
                        return Ok(PreparedReadStep {
                            next,
                            cursor,
                            message: Some(PortMessage::LineData { bytes, eol: false }),
                            input_bytes,
                            complete,
                        });
                    }
                }
                Ok(PreparedReadStep {
                    next,
                    cursor,
                    message: None,
                    input_bytes,
                    complete: true,
                })
            }
        }
    }
}
