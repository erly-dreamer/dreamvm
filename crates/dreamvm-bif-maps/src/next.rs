//! Resident map iterator production for the loaded OTP maps module.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotRole,
    YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed, YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};
use dreamvm_term::LexicalTermClass;

/// Produce the next resident iterator chain or association list.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "map_next",
    arity = 3,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn map_next_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed))
}

struct Seed;
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        6
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Argument(2),
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path, map, mode, entries, output, reversed] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Next {
            path: *path,
            map: *map,
            mode: *mode,
            entries: *entries,
            output: *output,
            reversed: *reversed,
            phase: Phase::Validate,
            list: false,
            ordered: false,
            snapshot: None,
            wanted: None,
            scan: None,
            item: None,
            key: None,
            value: None,
        }))
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Validate,
    ReverseKeys,
    Open,
    Snapshot,
    NextKey,
    Scan,
    Convert,
    Build,
}
struct Next {
    path: YieldingRootId,
    map: YieldingRootId,
    mode: YieldingRootId,
    entries: YieldingRootId,
    output: YieldingRootId,
    reversed: YieldingRootId,
    phase: Phase,
    list: bool,
    ordered: bool,
    snapshot: Option<YieldingMapSnapshotId>,
    wanted: Option<YieldingRootId>,
    scan: Option<YieldingRootId>,
    item: Option<YieldingRootId>,
    key: Option<YieldingRootId>,
    value: Option<YieldingRootId>,
}

impl Next {
    fn badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions })
    }
    fn clear_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        for root in [&mut self.item, &mut self.key, &mut self.value] {
            if let Some(root) = root.take() {
                context.release_root(root)?;
            }
        }
        Ok(())
    }
}

impl YieldingBifContinuation for Next {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0;
        while reductions < 256 {
            reductions += 1;
            match self.phase {
                Phase::Validate => {
                    let LexicalTermClass::Map { pairs } = context.etf_term_class(self.map)? else {
                        return self.badarg(context, reductions);
                    };
                    self.list = match context.etf_term_class(self.mode)? {
                        LexicalTermClass::Nil | LexicalTermClass::ListCell => true,
                        LexicalTermClass::Atom
                            if context
                                .atom_identity(self.mode)?
                                .is_some_and(|atom| atom.as_str() == "iterator") =>
                        {
                            false
                        }
                        _ => return self.badarg(context, reductions),
                    };
                    let path_class = context.etf_term_class(self.path)?;
                    self.ordered = !self.list
                        && matches!(
                            path_class,
                            LexicalTermClass::Nil | LexicalTermClass::ListCell
                        );
                    if !self.ordered {
                        let Some(path) = context.small_integer(self.path)? else {
                            return self.badarg(context, reductions);
                        };
                        if path < 0 || (pairs <= 32 && path as u64 > pairs as u64) {
                            return self.badarg(context, reductions);
                        }
                        // Loaded maps:iterator starts at zero. No private HAMT
                        // path escapes because this continuation returns the
                        // complete chain through bounded resident slices.
                        if pairs > 32 && path != 0 {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                    if self.list {
                        context.replace_root(self.entries, &[self.mode], |builder, roots| {
                            let tail = builder.existing(roots.get(0).unwrap())?;
                            builder.select_result(tail)
                        })?;
                    } else {
                        context.replace_root(self.output, &[], |builder, _| {
                            let none = builder.atom(erly_symbols::Atom::known("none"))?;
                            builder.select_result(none)
                        })?;
                    }
                    self.phase = if self.ordered {
                        Phase::ReverseKeys
                    } else {
                        Phase::Open
                    };
                }
                Phase::ReverseKeys => {
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                self.path = self.reversed;
                                self.phase = Phase::Open;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context, reductions),
                        }
                    }
                    let key = self.wanted.unwrap();
                    context.replace_root(
                        self.reversed,
                        &[key, self.reversed],
                        |builder, roots| {
                            let key = builder.existing(roots.get(0).unwrap())?;
                            let tail = builder.existing(roots.get(1).unwrap())?;
                            let list = builder.cons(key, tail)?;
                            builder.select_result(list)
                        },
                    )?;
                    context.release_root(key)?;
                    self.wanted = None;
                }
                Phase::Open => {
                    let direction = if self.list || self.ordered {
                        YieldingMapSnapshotDirection::Reverse
                    } else {
                        YieldingMapSnapshotDirection::Forward
                    };
                    self.snapshot = context.open_map_snapshot(
                        self.map,
                        direction,
                        YieldingMapSnapshotRole::Association,
                    )?;
                    if self.snapshot.is_none() {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    self.phase = Phase::Snapshot;
                }
                Phase::Snapshot => {
                    match context.advance_map_snapshot(self.snapshot.unwrap(), self.entries)? {
                        YieldingMapSnapshotStep::Pending { reductions: work } => {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: reductions
                                    .saturating_add(u32::try_from(work).unwrap_or(u32::MAX)),
                            });
                        }
                        YieldingMapSnapshotStep::Advanced { has_more: true } => reductions += 4,
                        YieldingMapSnapshotStep::End
                        | YieldingMapSnapshotStep::Advanced { has_more: false } => {
                            if self.list {
                                context.return_root(self.entries)?;
                                return Ok(YieldingBifStep::Complete { reductions });
                            }
                            self.phase = if self.ordered {
                                Phase::NextKey
                            } else {
                                Phase::Convert
                            };
                        }
                    }
                }
                Phase::NextKey => {
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                context.return_root(self.output)?;
                                return Ok(YieldingBifStep::Complete { reductions });
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context, reductions),
                        }
                    }
                    if self.scan.is_none() {
                        self.scan = Some(context.retain_root(self.entries)?);
                    }
                    self.phase = Phase::Scan;
                }
                Phase::Scan => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.scan.unwrap())? {
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Nil => return self.badarg(context, reductions),
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(self.item.unwrap(), 0)?);
                    }
                    match context.advance_semantic_pair(
                        self.wanted.unwrap(),
                        self.key.unwrap(),
                        YieldingSemanticPurpose::ExactEquality,
                        64,
                    )? {
                        YieldingSemanticStep::Pending { reductions: work } => {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: reductions.saturating_add(work),
                            });
                        }
                        YieldingSemanticStep::Ready {
                            result: YieldingSemanticResult::Equality(false),
                            reductions: work,
                        } => {
                            reductions = reductions.saturating_add(work);
                            self.clear_pair(context)?;
                        }
                        YieldingSemanticStep::Ready {
                            result: YieldingSemanticResult::Equality(true),
                            reductions: work,
                        } => {
                            reductions = reductions.saturating_add(work);
                            self.phase = Phase::Build;
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                Phase::Convert => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.entries)? {
                            YieldingListCell::Nil => {
                                context.return_root(self.output)?;
                                return Ok(YieldingBifStep::Complete { reductions });
                            }
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    self.phase = Phase::Build;
                }
                Phase::Build => {
                    let item = self.item.unwrap();
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(item, 0)?);
                    }
                    if self.value.is_none() {
                        self.value = Some(context.retain_tuple_element(item, 1)?);
                    }
                    let key = self.wanted.unwrap_or(self.key.unwrap());
                    context.replace_root(
                        self.output,
                        &[key, self.value.unwrap(), self.output],
                        |builder, roots| {
                            let key = builder.existing(roots.get(0).unwrap())?;
                            let value = builder.existing(roots.get(1).unwrap())?;
                            let tail = builder.existing(roots.get(2).unwrap())?;
                            let result = builder.tuple(&[key, value, tail])?;
                            builder.select_result(result)
                        },
                    )?;
                    self.clear_pair(context)?;
                    if let Some(wanted) = self.wanted.take() {
                        context.release_root(wanted)?;
                    }
                    if let Some(scan) = self.scan.take() {
                        context.release_root(scan)?;
                    }
                    self.phase = if self.ordered {
                        Phase::NextKey
                    } else {
                        Phase::Convert
                    };
                }
            }
        }
        Ok(YieldingBifStep::Yielded { reductions })
    }
}
