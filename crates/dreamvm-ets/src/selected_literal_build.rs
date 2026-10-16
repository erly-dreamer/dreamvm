//! Bounded qualified literal projection into the existing term build session.

use erly_symbols::Atom;
use std::sync::Arc;

use crate::{
    SelectedTraceProgramLiteralCapacity, SelectedTraceProgramLiteralCursor,
    SelectedTraceProgramLiteralProgress, SelectedTraceProgramLiteralRejection,
};
use dreamvm_term::{
    CanonicalMapBuildBudget, FragmentBigIntSign, FunKind, OwnedTermBoundedVisitEvent as Event,
    OwnedTermBoundedVisitor, OwnedTermFunHeader, PreparedTermBuildPlan,
    RegionSetTermBuildRejection, SelectedTermBuildProgress, SelectedTermBuildSession,
    SelectedTermBuildStep as Step,
};

pub enum Failure {
    Storage,
    RetainedStorage,
    Semantic,
    Resource,
    MapKeyCollision,
}

fn build_failure(failure: RegionSetTermBuildRejection) -> Failure {
    match failure {
        RegionSetTermBuildRejection::Allocation => Failure::Storage,
        RegionSetTermBuildRejection::Capacity => Failure::Resource,
        _ => Failure::Semantic,
    }
}

struct EventSlot(Option<Event>);
impl OwnedTermBoundedVisitor for EventSlot {
    type Error = ();
    fn visit(&mut self, event: Event) -> Result<(), ()> {
        if self.0.is_some() {
            return Err(());
        }
        self.0 = Some(event);
        Ok(())
    }
}

enum Frame {
    Tuple(usize),
    Cons,
    Map(usize),
    Fun(OwnedTermFunHeader),
    Record {
        module: Atom,
        name: Atom,
        exported: bool,
        count: usize,
        names: Vec<Atom>,
    },
    BigInt {
        negative: bool,
        count: usize,
        limbs: Vec<u64>,
    },
    Binary {
        bits: u64,
        seen: u64,
        bytes: Vec<u8>,
    },
}

#[allow(
    clippy::large_enum_variant,
    reason = "literal completion transfers its retained plan without another allocation"
)]
pub enum Progress {
    Pending {
        work_charged: usize,
    },
    Ready {
        work_charged: usize,
        plan: PreparedTermBuildPlan,
    },
}

/// A storage refusal invalidates the partial builder. The ETS holder retains
/// the canonical program, so the caller recreates this pure projection from
/// the same qualified literal before retrying. No destination effect occurs.
pub struct LiteralBuild {
    cursor: SelectedTraceProgramLiteralCursor,
    event: EventSlot,
    source_ready: bool,
    capacity: Option<SelectedTraceProgramLiteralCapacity>,
    frames: Vec<Frame>,
    close: Option<Frame>,
    session: SelectedTermBuildSession,
    atom_rewrite: Option<Arc<Vec<(u32, Atom)>>>,
}

/// Inert exact custody of the current immutable literal build.
pub struct LiteralBuildTransfer {
    cursor: SelectedTraceProgramLiteralCursor,
    event: EventSlot,
    source_ready: bool,
    capacity: Option<SelectedTraceProgramLiteralCapacity>,
    frames: Vec<Frame>,
    close: Option<Frame>,
    session: dreamvm_term::SelectedTermBuildSessionTransfer,
    atom_rewrite: Option<Arc<Vec<(u32, Atom)>>>,
}

impl LiteralBuild {
    pub fn into_transfer(self) -> LiteralBuildTransfer {
        let Self {
            cursor,
            event,
            source_ready,
            capacity,
            frames,
            close,
            session,
            atom_rewrite,
        } = self;
        let session = session.into_transfer();
        LiteralBuildTransfer {
            cursor,
            event,
            source_ready,
            capacity,
            frames,
            close,
            session,
            atom_rewrite,
        }
    }
}

impl LiteralBuildTransfer {
    pub fn restore(self) -> LiteralBuild {
        let Self {
            cursor,
            event,
            source_ready,
            capacity,
            frames,
            close,
            session,
            atom_rewrite,
        } = self;
        let session = session.restore();
        LiteralBuild {
            cursor,
            event,
            source_ready,
            capacity,
            frames,
            close,
            session,
            atom_rewrite,
        }
    }
}

impl LiteralBuild {
    pub fn new(cursor: SelectedTraceProgramLiteralCursor) -> Self {
        Self {
            cursor,
            event: EventSlot(None),
            source_ready: false,
            capacity: None,
            frames: Vec::new(),
            close: None,
            session: SelectedTermBuildSession::new(),
            atom_rewrite: None,
        }
    }

    pub(crate) fn for_source_rewrite(
        cursor: SelectedTraceProgramLiteralCursor,
        atoms: Arc<Vec<(u32, Atom)>>,
    ) -> Self {
        let mut build = Self::new(cursor);
        build.atom_rewrite = Some(atoms);
        build
    }

    pub fn with_session(
        cursor: SelectedTraceProgramLiteralCursor,
        session: SelectedTermBuildSession,
    ) -> Self {
        let mut build = Self::new(cursor);
        build.session = session;
        build
    }

    /// Append one qualified literal without sealing the enclosing expression.
    pub(super) fn resume_child(
        &mut self,
    ) -> Result<Option<SelectedTermBuildSession>, (Failure, usize)> {
        if self.source_ready
            && self.frames.is_empty()
            && self.close.is_none()
            && self.event.0.is_none()
        {
            return Ok(Some(core::mem::replace(
                &mut self.session,
                SelectedTermBuildSession::new(),
            )));
        }
        match self.resume(1) {
            Ok(Progress::Pending { .. }) => Ok(None),
            Ok(Progress::Ready { .. }) => Err((Failure::Semantic, 0)),
            Err(failure) => Err(failure),
        }
    }

    fn push(&mut self, frame: Frame) -> Result<(), Failure> {
        self.frames.try_reserve(1).map_err(|_| Failure::Storage)?;
        self.frames.push(frame);
        Ok(())
    }

    fn apply_close(&mut self) -> Result<(), Failure> {
        if matches!(self.close, Some(Frame::BigInt { .. })) {
            let Some(Frame::BigInt {
                negative,
                count,
                limbs,
            }) = self.close.take()
            else {
                unreachable!("selected magnitude close retains its source");
            };
            if limbs.len() != count {
                return Err(Failure::Semantic);
            }
            return match self.session.apply_owned_integer_magnitude(negative, limbs) {
                Ok(()) => Ok(()),
                Err((limbs, failure)) => {
                    self.close = Some(Frame::BigInt {
                        negative,
                        count,
                        limbs,
                    });
                    Err(match build_failure(failure) {
                        Failure::Storage => Failure::RetainedStorage,
                        failure => failure,
                    })
                }
            };
        }
        let frame = self.close.as_ref().ok_or(Failure::Semantic)?;
        let step = match frame {
            Frame::Tuple(arity) => Step::Tuple(*arity),
            Frame::Cons => Step::List(1),
            Frame::Map(count) => Step::Map {
                pair_count: *count,
                budget: CanonicalMapBuildBudget::new(
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                ),
            },
            Frame::Fun(header) => match header.kind {
                FunKind::External => Step::ExternalFun {
                    module: &header.module,
                    function: &header.function,
                    arity: header.arity,
                },
                FunKind::Local => Step::LocalFun {
                    module: &header.module,
                    creator: header.creator.as_ref().ok_or(Failure::Semantic)?,
                    arity: header.arity,
                    index: header.index,
                    old_index: header.old_index,
                    old_uniq: header.old_uniq,
                    new_uniq: header.new_uniq.ok_or(Failure::Semantic)?,
                    environment_count: header.env_len,
                },
            },
            Frame::Record {
                module,
                name,
                exported,
                count,
                names,
            } => {
                if names.len() != *count {
                    return Err(Failure::Semantic);
                }
                Step::NativeRecord {
                    module,
                    name,
                    is_exported: *exported,
                    field_names: names,
                }
            }
            Frame::BigInt { .. } => unreachable!("owned magnitude uses its retained transfer"),
            Frame::Binary { bits, seen, bytes } => {
                if bits != seen {
                    return Err(Failure::Semantic);
                }
                Step::BitBinary {
                    bytes,
                    bit_len: *bits,
                }
            }
        };
        match self.session.apply_bounded(step, 1).map_err(build_failure)? {
            SelectedTermBuildProgress::Pending { .. } => {}
            SelectedTermBuildProgress::Complete { .. } => {
                if self.atom_rewrite.is_some()
                    && let Frame::Map(expected) = frame
                {
                    let actual = self
                        .session
                        .completed_map_pair_count()
                        .ok_or(Failure::Semantic)?;
                    if actual < *expected {
                        return Err(Failure::MapKeyCollision);
                    }
                    if actual != *expected {
                        return Err(Failure::Semantic);
                    }
                }
                self.close = None;
            }
        }
        Ok(())
    }

    fn consume_event(&mut self) -> Result<(), Failure> {
        let event = self.event.0.take().ok_or(Failure::Semantic)?;
        let simple = match event {
            Event::BeginTuple { arity } => {
                self.push(Frame::Tuple(arity))?;
                return Ok(());
            }
            Event::BeginCons => {
                self.push(Frame::Cons)?;
                return Ok(());
            }
            Event::BeginMap { pair_count } => {
                self.push(Frame::Map(pair_count))?;
                return Ok(());
            }
            Event::BeginFun(header) => {
                self.push(Frame::Fun(header))?;
                return Ok(());
            }
            Event::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => {
                self.push(Frame::Record {
                    module,
                    name,
                    exported: is_exported,
                    count: field_count,
                    names: Vec::new(),
                })?;
                return Ok(());
            }
            Event::NativeRecordField { atom, .. } => {
                let Some(Frame::Record { count, names, .. }) = self.frames.last_mut() else {
                    return Err(Failure::Semantic);
                };
                if names.len() >= *count {
                    return Err(Failure::Semantic);
                }
                names.try_reserve(1).map_err(|_| Failure::Storage)?;
                names.push(atom);
                return Ok(());
            }
            // Qualified serialization keeps definition-order values paired
            // with definition-order names. This announcement belongs only to
            // the portable-hash cursor's atom-index ordering.
            Event::NativeRecordValue { .. } => return Err(Failure::Semantic),
            Event::BeginBigInt { sign, limb_count } => {
                if limb_count > isize::MAX as usize / std::mem::size_of::<u64>() {
                    return Err(Failure::Resource);
                }
                let mut limbs = Vec::new();
                limbs
                    .try_reserve_exact(limb_count)
                    .map_err(|_| Failure::Storage)?;
                if limbs.capacity() != limb_count {
                    return Err(Failure::Storage);
                }
                self.push(Frame::BigInt {
                    negative: matches!(sign, FragmentBigIntSign::Negative),
                    count: limb_count,
                    limbs,
                })?;
                return Ok(());
            }
            Event::BigIntLimb(limb) => {
                let Some(Frame::BigInt { count, limbs, .. }) = self.frames.last_mut() else {
                    return Err(Failure::Semantic);
                };
                if limbs.len() >= *count {
                    return Err(Failure::Semantic);
                }
                limbs.try_reserve(1).map_err(|_| Failure::Storage)?;
                limbs.push(limb);
                return Ok(());
            }
            Event::BeginBinary { bit_len, .. } => {
                self.push(Frame::Binary {
                    bits: bit_len,
                    seen: 0,
                    bytes: Vec::new(),
                })?;
                return Ok(());
            }
            Event::BinaryChunk { bits, width } => {
                let Some(Frame::Binary {
                    bits: total,
                    seen,
                    bytes,
                }) = self.frames.last_mut()
                else {
                    return Err(Failure::Semantic);
                };
                if width == 0
                    || width > 64
                    || seen
                        .checked_add(u64::from(width))
                        .is_none_or(|end| end > *total)
                {
                    return Err(Failure::Semantic);
                }
                bytes.try_reserve(9).map_err(|_| Failure::Storage)?;
                for index in 0..width {
                    if *seen % 8 == 0 {
                        bytes.push(0);
                    }
                    let byte = bytes.last_mut().ok_or(Failure::Semantic)?;
                    *byte |= (((bits >> (63 - index)) & 1) as u8) << (7 - (*seen % 8));
                    *seen += 1;
                }
                return Ok(());
            }
            Event::End | Event::EndBigInt | Event::EndBinary => {
                let frame = self.frames.pop().ok_or(Failure::Semantic)?;
                let correct = match &event {
                    Event::EndBigInt => matches!(frame, Frame::BigInt { .. }),
                    Event::EndBinary => matches!(frame, Frame::Binary { .. }),
                    _ => !matches!(frame, Frame::BigInt { .. } | Frame::Binary { .. }),
                };
                if !correct {
                    return Err(Failure::Semantic);
                }
                self.close = Some(frame);
                return Ok(());
            }
            event => event,
        };
        let step = match &simple {
            Event::Small(value) => Step::Small(*value),
            Event::Atom(atom) => {
                let atom = if let Some(atoms) = &self.atom_rewrite {
                    match crate::selected_trace_match::parse_ets_dollar_var(atom.as_str())
                        .map_err(|_| Failure::Semantic)?
                    {
                        Some(label) => {
                            let ordinal = atoms
                                .binary_search_by_key(&label, |(original, _)| *original)
                                .map_err(|_| Failure::Semantic)?;
                            &atoms[ordinal].1
                        }
                        None => atom,
                    }
                } else {
                    atom
                };
                Step::Atom(atom)
            }
            Event::Nil => Step::Nil,
            Event::Float(value) => Step::Float(*value),
            Event::Reference(value) => Step::Reference(value),
            Event::Pid(value) => Step::Pid(value),
            Event::Port(value) => Step::Port(value),
            _ => return Err(Failure::Semantic),
        };
        match self.session.apply_bounded(step, 1).map_err(build_failure)? {
            SelectedTermBuildProgress::Complete { .. } => Ok(()),
            SelectedTermBuildProgress::Pending { .. } => Err(Failure::Semantic),
        }
    }

    pub fn resume(&mut self, budget: usize) -> Result<Progress, (Failure, usize)> {
        let mut charged = 0;
        while charged < budget {
            let result = if let Some(required) = self.capacity {
                match self.cursor.reserve_capacity(required) {
                    Ok(()) => {
                        self.capacity = None;
                        Ok(())
                    }
                    Err(SelectedTraceProgramLiteralRejection::Storage) => Err(Failure::Storage),
                    Err(_) => Err(Failure::Semantic),
                }
            } else if self.close.is_some() {
                self.apply_close()
            } else if self.event.0.is_some() {
                self.consume_event()
            } else if self.source_ready {
                if !self.frames.is_empty() {
                    return Err((Failure::Semantic, charged));
                }
                match self.session.finish_bounded(1) {
                    Ok((Some(plan), work)) => {
                        return Ok(Progress::Ready {
                            work_charged: charged + work,
                            plan,
                        });
                    }
                    Ok((None, work)) => {
                        charged += work.max(1);
                        continue;
                    }
                    Err(error) => return Err((build_failure(error), charged)),
                }
            } else {
                match self.cursor.resume(&mut self.event, 1) {
                    Ok(SelectedTraceProgramLiteralProgress::Pending { work_charged }) => {
                        charged += work_charged;
                        continue;
                    }
                    Ok(SelectedTraceProgramLiteralProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => {
                        charged += work_charged;
                        self.capacity = Some(required);
                        continue;
                    }
                    Ok(SelectedTraceProgramLiteralProgress::Ready { work_charged }) => {
                        charged += work_charged;
                        self.source_ready = true;
                        continue;
                    }
                    Err(error) => {
                        return Err((
                            match error.rejection {
                                SelectedTraceProgramLiteralRejection::Storage => Failure::Storage,
                                _ => Failure::Semantic,
                            },
                            charged + error.work_charged,
                        ));
                    }
                }
            };
            result.map_err(|failure| {
                // Collision detection follows a completed canonical map close.
                // Retain that close debit even though no plan is published.
                let work = charged + usize::from(matches!(&failure, Failure::MapKeyCollision));
                (failure, work)
            })?;
            charged += 1;
        }
        Ok(Progress::Pending {
            work_charged: charged,
        })
    }
}
