//! OTP's conditional whole-source match-variable compaction.
//!
//! The original validator chooses the trigger. This continuation reads its
//! completed syntax index, then uses the existing literal plan builder and
//! caller-owned destination admission. It owns no runtime lease or word.

use super::{
    SelectedTraceMatchCompileFailure as Failure, SelectedTraceMatchCompileRejection as Rejection,
    SelectedTraceProgramLiteralCursor, SourceIndexBuilder, SourceNodeKind, parse_ets_dollar_var,
};
use crate::selected_literal_build::{self as literal, LiteralBuild};
use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan};
use erly_symbols::Atom;
use std::sync::Arc;

enum Stage {
    Collect(usize),
    Sort { next: usize, at: usize },
    Deduplicate { read: usize, write: usize },
    Atoms(usize),
    Build,
    AwaitBuild,
}

pub(super) enum SourceNormalizationProgress {
    Pending { work_charged: usize },
    NeedBuild { work_charged: usize },
}

pub(super) struct SourceNormalization {
    original: OwnedTerm,
    labels: Vec<u32>,
    atoms: Vec<(u32, Atom)>,
    map: Option<Arc<Vec<(u32, Atom)>>>,
    stage: Stage,
    builder: Option<literal::LiteralBuildTransfer>,
    plan: Option<dreamvm_term::PreparedTermBuildPlanTransfer>,
    plan_taken: bool,
}

pub(super) struct NormalizedSource {
    pub source: OwnedTerm,
    pub original: OwnedTerm,
    pub atoms: Arc<Vec<(u32, Atom)>>,
}

impl SourceNormalization {
    pub fn new(original: OwnedTerm) -> Self {
        Self {
            original,
            labels: Vec::new(),
            atoms: Vec::new(),
            map: None,
            stage: Stage::Collect(0),
            builder: None,
            plan: None,
            plan_taken: false,
        }
    }

    pub fn original(&self) -> OwnedTerm {
        self.original.clone()
    }

    pub fn build_pending(&self) -> bool {
        self.plan.is_some()
    }

    pub fn take_build(&mut self) -> Option<PreparedTermBuildPlan> {
        let plan = self.plan.take()?;
        self.plan_taken = true;
        Some(plan.restore())
    }

    pub fn restore_build(&mut self, plan: PreparedTermBuildPlan) -> Result<(), Rejection> {
        if !matches!(self.stage, Stage::AwaitBuild) || !self.plan_taken {
            return Err(Rejection::Terminal);
        }
        self.plan = Some(plan.into_transfer());
        self.plan_taken = false;
        Ok(())
    }

    pub fn finish(self, source: OwnedTerm) -> Result<NormalizedSource, Rejection> {
        if !matches!(self.stage, Stage::AwaitBuild) || !self.plan_taken {
            return Err(Rejection::Terminal);
        }
        Ok(NormalizedSource {
            source,
            original: self.original,
            atoms: self.map.ok_or(Rejection::SourceProjection)?,
        })
    }

    pub fn resume(
        &mut self,
        index: &SourceIndexBuilder,
        budget: usize,
    ) -> Result<SourceNormalizationProgress, Failure> {
        let mut charged = 0;
        let progress = (|| {
            while charged < budget {
                match &mut self.stage {
                    Stage::Collect(next) => {
                        if let Some(node) = index.nodes.get(*next) {
                            if let SourceNodeKind::Atom(atom) = &node.kind
                                && let Some(label) = parse_ets_dollar_var(atom.as_str())?
                            {
                                self.labels.try_reserve(1).map_err(|_| Rejection::Storage)?;
                                self.labels.push(label);
                            }
                            *next += 1;
                        } else {
                            self.stage = Stage::Sort { next: 1, at: 1 };
                        }
                    }
                    Stage::Sort { next, at } => {
                        if *next >= self.labels.len() {
                            self.stage = Stage::Deduplicate { read: 0, write: 0 };
                        } else if *at > 0 && self.labels[*at - 1] > self.labels[*at] {
                            self.labels.swap(*at - 1, *at);
                            *at -= 1;
                        } else {
                            *next += 1;
                            *at = *next;
                        }
                    }
                    Stage::Deduplicate { read, write } => {
                        if *read == self.labels.len() {
                            self.labels.truncate(*write);
                            self.atoms
                                .try_reserve_exact(*write)
                                .map_err(|_| Rejection::Storage)?;
                            self.stage = Stage::Atoms(0);
                        } else {
                            let label = self.labels[*read];
                            if *write == 0 || self.labels[*write - 1] != label {
                                self.labels[*write] = label;
                                *write += 1;
                            }
                            *read += 1;
                        }
                    }
                    Stage::Atoms(next) => {
                        if let Some(label) = self.labels.get(*next) {
                            let name = format!("${next}");
                            let atom = Atom::from_utf8(name.as_bytes())
                                .map_err(|_| Rejection::SourceProjection)?;
                            self.atoms.push((*label, atom));
                            *next += 1;
                        } else {
                            let atoms = Arc::new(std::mem::take(&mut self.atoms));
                            self.builder = Some(
                                LiteralBuild::for_source_rewrite(
                                    SelectedTraceProgramLiteralCursor::from_source(
                                        self.original.clone(),
                                        0,
                                    ),
                                    atoms.clone(),
                                )
                                .into_transfer(),
                            );
                            self.map = Some(atoms);
                            self.stage = Stage::Build;
                        }
                    }
                    Stage::Build => {
                        let mut builder = self
                            .builder
                            .take()
                            .ok_or(Rejection::SourceProjection)?
                            .restore();
                        let progress = builder.resume(budget - charged);
                        self.builder = Some(builder.into_transfer());
                        match progress {
                            Ok(literal::Progress::Pending { work_charged }) => {
                                return Ok(SourceNormalizationProgress::Pending {
                                    work_charged: charged + work_charged,
                                });
                            }
                            Ok(literal::Progress::Ready { work_charged, plan }) => {
                                self.plan = Some(plan.into_transfer());
                                self.builder = None;
                                self.stage = Stage::AwaitBuild;
                                return Ok(SourceNormalizationProgress::NeedBuild {
                                    work_charged: charged + work_charged,
                                });
                            }
                            Err((failure, work_charged)) => {
                                charged += work_charged;
                                return Err(match failure {
                                    literal::Failure::Storage
                                    | literal::Failure::RetainedStorage => Rejection::Storage,
                                    literal::Failure::Resource => Rejection::SystemLimit,
                                    literal::Failure::MapKeyCollision => Rejection::Invalid(
                                        "match-variable rewriting collapses map keys",
                                    ),
                                    literal::Failure::Semantic => Rejection::SourceProjection,
                                });
                            }
                        }
                    }
                    Stage::AwaitBuild => {
                        return Ok(SourceNormalizationProgress::NeedBuild {
                            work_charged: charged,
                        });
                    }
                }
                charged += 1;
            }
            Ok(SourceNormalizationProgress::Pending {
                work_charged: charged,
            })
        })();
        progress.map_err(|rejection| Failure {
            rejection,
            work_charged: charged,
        })
    }
}
