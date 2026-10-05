//! Bounded host-side diagnostics over immutable canonical exception values.

use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent as Event, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection,
};
use std::fmt::{self, Write};

const MAX_BYTES: usize = 8192;
const MAX_WORK: usize = 4096;

#[derive(Clone, Copy)]
enum Frame {
    Tuple(usize),
    Cons(usize),
    Map(usize),
    Binary(usize),
    Opaque,
}

#[derive(Clone, Copy)]
enum Refusal {
    Truncated,
    Unavailable,
}

#[derive(Default)]
struct ReasonWriter {
    text: String,
    frames: Vec<Frame>,
    limbs: Vec<u64>,
    negative: bool,
}

impl Write for ReasonWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > MAX_BYTES.saturating_sub(self.text.len()) {
            return Err(fmt::Error);
        }
        self.text.try_reserve(text.len()).map_err(|_| fmt::Error)?;
        self.text.push_str(text);
        Ok(())
    }
}

impl ReasonWriter {
    fn atom(&mut self, atom: &erly_symbols::Atom) -> Result<(), Refusal> {
        let name = atom.as_str();
        self.write_char('\'').map_err(|_| Refusal::Truncated)?;
        for character in name.chars() {
            match character {
                '\'' | '\\' => write!(self, "\\{character}"),
                '\n' => self.write_str("\\n"),
                '\r' => self.write_str("\\r"),
                '\t' => self.write_str("\\t"),
                c if c.is_control() => write!(self, "\\x{{{:x}}}", u32::from(c)),
                c => self.write_char(c),
            }
            .map_err(|_| Refusal::Truncated)?;
        }
        self.write_char('\'').map_err(|_| Refusal::Truncated)
    }

    fn child(&mut self) -> Result<(), Refusal> {
        let separator = match self.frames.last_mut() {
            Some(Frame::Tuple(n)) => {
                let sep = if *n == 0 { "" } else { "," };
                *n += 1;
                sep
            }
            Some(Frame::Cons(n)) => {
                let sep = if *n == 0 { "" } else { "|" };
                *n += 1;
                sep
            }
            Some(Frame::Map(n)) => {
                let sep = if *n == 0 {
                    ""
                } else if *n % 2 == 1 {
                    "=>"
                } else {
                    ","
                };
                *n += 1;
                sep
            }
            _ => "",
        };
        self.write_str(separator).map_err(|_| Refusal::Truncated)
    }

    fn begin(&mut self, frame: Frame, text: &str) -> Result<(), Refusal> {
        self.child()?;
        self.frames
            .try_reserve(1)
            .map_err(|_| Refusal::Unavailable)?;
        self.write_str(text).map_err(|_| Refusal::Truncated)?;
        self.frames.push(frame);
        Ok(())
    }
}

impl OwnedTermBoundedVisitor for ReasonWriter {
    type Error = Refusal;
    fn visit(&mut self, event: Event) -> Result<(), Refusal> {
        // Fun/native-record children belong to the opaque diagnostic identity,
        // whose canonical header is sufficient for a human-readable reason.
        if matches!(self.frames.last(), Some(Frame::Opaque)) {
            match event {
                Event::BeginTuple { .. }
                | Event::BeginCons
                | Event::BeginMap { .. }
                | Event::BeginFun(_)
                | Event::BeginNativeRecord { .. } => {
                    self.frames
                        .try_reserve(1)
                        .map_err(|_| Refusal::Unavailable)?;
                    self.frames.push(Frame::Opaque);
                }
                Event::End => {
                    self.frames.pop();
                }
                _ => {}
            }
            return Ok(());
        }
        match event {
            Event::BeginTuple { .. } => return self.begin(Frame::Tuple(0), "{"),
            Event::BeginCons => return self.begin(Frame::Cons(0), "["),
            Event::BeginMap { .. } => return self.begin(Frame::Map(0), "#{"),
            Event::End => {
                let closing = match self.frames.pop() {
                    Some(Frame::Tuple(_)) => "}",
                    Some(Frame::Cons(_)) => "]",
                    Some(Frame::Map(_)) => "}",
                    _ => return Err(Refusal::Unavailable),
                };
                return self.write_str(closing).map_err(|_| Refusal::Truncated);
            }
            Event::BeginBinary { .. } => return self.begin(Frame::Binary(0), "<<"),
            Event::BinaryChunk { bits, width } => {
                let Some(Frame::Binary(count)) = self.frames.last_mut() else {
                    return Err(Refusal::Unavailable);
                };
                let separator = if *count == 0 { "" } else { "," };
                *count += 1;
                return write!(self, "{separator}{}:{width}", bits >> (64 - width))
                    .map_err(|_| Refusal::Truncated);
            }
            Event::EndBinary => {
                if !matches!(self.frames.pop(), Some(Frame::Binary(_))) {
                    return Err(Refusal::Unavailable);
                }
                return self.write_str(">>").map_err(|_| Refusal::Truncated);
            }
            Event::BeginBigInt { sign, limb_count } => {
                self.child()?;
                self.limbs.clear();
                if limb_count > MAX_WORK {
                    return Err(Refusal::Truncated);
                }
                self.limbs
                    .try_reserve(limb_count)
                    .map_err(|_| Refusal::Unavailable)?;
                self.negative = matches!(sign, dreamvm_term::FragmentBigIntSign::Negative);
                return Ok(());
            }
            Event::BigIntLimb(limb) => {
                self.limbs.push(limb);
                return Ok(());
            }
            Event::EndBigInt => {
                // Take the scalar scratch so formatting can borrow the writer.
                let limbs = std::mem::take(&mut self.limbs);
                let significant = limbs
                    .iter()
                    .rposition(|limb| *limb != 0)
                    .map_or(0, |index| index + 1);
                if significant == 0 {
                    return self.write_char('0').map_err(|_| Refusal::Truncated);
                }
                if self.negative {
                    self.write_char('-').map_err(|_| Refusal::Truncated)?;
                }
                self.write_str("16#").map_err(|_| Refusal::Truncated)?;
                for (index, limb) in limbs[..significant].iter().rev().enumerate() {
                    if index == 0 {
                        write!(self, "{limb:x}")
                    } else {
                        write!(self, "{limb:016x}")
                    }
                    .map_err(|_| Refusal::Truncated)?;
                }
                return Ok(());
            }
            Event::BeginFun(header) => {
                self.begin(Frame::Opaque, "#Fun<")?;
                self.atom(&header.module)?;
                self.write_char(':').map_err(|_| Refusal::Truncated)?;
                self.atom(&header.function)?;
                return write!(self, "/{}>", header.arity).map_err(|_| Refusal::Truncated);
            }
            Event::BeginNativeRecord { module, name, .. } => {
                self.begin(Frame::Opaque, "#NativeRecord<")?;
                self.atom(&module)?;
                self.write_char(':').map_err(|_| Refusal::Truncated)?;
                self.atom(&name)?;
                return self.write_char('>').map_err(|_| Refusal::Truncated);
            }
            Event::NativeRecordField { .. } | Event::NativeRecordValue { .. } => return Ok(()),
            scalar => {
                self.child()?;
                match scalar {
                    Event::Small(value) => write!(self, "{value}"),
                    Event::Atom(value) => return self.atom(&value),
                    Event::Nil => self.write_str("[]"),
                    Event::Float(value) => write!(self, "{value:?}"),
                    Event::Reference(value) => write!(self, "{value}"),
                    Event::Pid(value) => write!(self, "{value}"),
                    Event::Port(value) => write!(self, "{value}"),
                    _ => return Err(Refusal::Unavailable),
                }
                .map_err(|_| Refusal::Truncated)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn reason(source: &OwnedTerm, output: &mut fmt::Formatter<'_>) -> fmt::Result {
    // Diagnostics do not export identities. Retain any magic-reference saves
    // in the cursor and discard them without invoking their publication hooks.
    let mut cursor = OwnedTermVisitCursor::new_with_deferred_magic(source.clone());
    let mut writer = ReasonWriter::default();
    let mut remaining = MAX_WORK;
    let diagnostic = loop {
        if remaining == 0 {
            break Some("<reason truncated>");
        }
        match cursor.resume(&mut writer, remaining.min(64)) {
            Ok(OwnedTermVisitCursorProgress::Ready { .. }) => break None,
            Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                remaining = remaining.saturating_sub(work_charged);
            }
            Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            }) => {
                remaining = remaining.saturating_sub(work_charged);
                if required > MAX_WORK {
                    break Some("<reason truncated>");
                }
                if cursor.reserve_work_capacity(required).is_err() {
                    break Some("<reason unavailable>");
                }
            }
            Err(failure) => {
                break Some(match failure.rejection {
                    OwnedTermVisitCursorRejection::Visitor(Refusal::Truncated) => {
                        "<reason truncated>"
                    }
                    OwnedTermVisitCursorRejection::Resource => "<reason contains native resource>",
                    _ => "<reason unavailable>",
                });
            }
        }
    };
    if let Some(diagnostic) = diagnostic {
        output.write_str(diagnostic)
    } else {
        output.write_str(&writer.text)
    }
}
