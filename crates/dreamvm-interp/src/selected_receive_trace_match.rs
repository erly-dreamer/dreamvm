//! Bounded source-free input paths for a parked receive trace program.
//!
//! OTP passes `[node(From), FromOrUndefined, Msg]` to a receive match spec.
//! The match workspace names paths into that list, while the receiver owns
//! `Msg` and the arrival holder owns `From`. This module retains only path
//! roles and work progress between scheduler slices.

use std::collections::VecDeque;

use dreamvm_ets::{
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceInputRole,
    SelectedTraceMatchEvaluationWorkspace,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedReceiveTraceInputRoot {
    /// A tail of OTP's three-element argument list, including final nil.
    ArgumentList(usize),
    NodeName,
    FromOrUndefined,
    Message,
    SelfPid,
    CallerMfa,
    ProcessDump,
}

/// A path whose later child steps are applied only under a lexical owner
/// borrow. No resident word, message root, or program source escapes here.
pub(crate) struct SelectedReceiveTraceInputPath {
    root: SelectedReceiveTraceInputRoot,
    steps: VecDeque<SelectedTraceInputPathStep>,
    nested_start: usize,
}

impl SelectedReceiveTraceInputPath {
    pub(crate) fn root(&self) -> SelectedReceiveTraceInputRoot {
        self.root
    }

    pub(crate) fn nested_steps(&self) -> impl Iterator<Item = SelectedTraceInputPathStep> + '_ {
        self.steps.iter().skip(self.nested_start).copied()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedReceiveTraceInputPathRejection {
    EmptyWorkBudget,
    ForeignPath,
    InvalidPath,
    Storage,
    Terminal,
}

pub(crate) enum SelectedReceiveTraceInputPathProgress {
    Pending {
        work_charged: usize,
    },
    Ready {
        path: SelectedReceiveTraceInputPath,
        work_charged: usize,
    },
}

/// Walk evaluator-owned parent links in bounded steps. A failed reserve leaves
/// the current link unconsumed, so a later scheduler slice retries exactly it.
pub(crate) struct SelectedReceiveTraceInputPathClassifier {
    current: SelectedTraceInputPathId,
    steps: VecDeque<SelectedTraceInputPathStep>,
    terminal: bool,
}

impl SelectedReceiveTraceInputPathClassifier {
    pub(crate) fn new(path: SelectedTraceInputPathId) -> Self {
        Self {
            current: path,
            steps: VecDeque::new(),
            terminal: false,
        }
    }

    pub(crate) fn resume(
        &mut self,
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        work_budget: usize,
    ) -> Result<SelectedReceiveTraceInputPathProgress, SelectedReceiveTraceInputPathRejection> {
        if self.terminal {
            return Err(SelectedReceiveTraceInputPathRejection::Terminal);
        }
        if work_budget == 0 {
            return Err(SelectedReceiveTraceInputPathRejection::EmptyWorkBudget);
        }
        for charged in 0..work_budget {
            if let Some((parent, step)) = workspace.input_path_parent_step(self.current) {
                self.steps
                    .try_reserve(1)
                    .map_err(|_| SelectedReceiveTraceInputPathRejection::Storage)?;
                self.steps.push_front(step);
                self.current = parent;
                continue;
            }
            let role = workspace
                .input_path_root(self.current)
                .ok_or(SelectedReceiveTraceInputPathRejection::ForeignPath)?;
            let steps = std::mem::take(&mut self.steps);
            self.terminal = true;
            let path = SelectedReceiveTraceInputPath::classify(role, steps)?;
            return Ok(SelectedReceiveTraceInputPathProgress::Ready {
                path,
                work_charged: charged + 1,
            });
        }
        Ok(SelectedReceiveTraceInputPathProgress::Pending {
            work_charged: work_budget,
        })
    }
}

impl SelectedReceiveTraceInputPath {
    fn classify(
        role: SelectedTraceInputRole,
        steps: VecDeque<SelectedTraceInputPathStep>,
    ) -> Result<Self, SelectedReceiveTraceInputPathRejection> {
        let (root, nested_start) = match role {
            SelectedTraceInputRole::MatchedObject => {
                let mut argument = 0;
                let mut prefix = 0;
                while let Some(SelectedTraceInputPathStep::Child(1)) = steps.get(prefix) {
                    if argument == 3 {
                        return Err(SelectedReceiveTraceInputPathRejection::InvalidPath);
                    }
                    argument += 1;
                    prefix += 1;
                }
                match steps.get(prefix) {
                    None => (
                        SelectedReceiveTraceInputRoot::ArgumentList(argument),
                        prefix,
                    ),
                    Some(SelectedTraceInputPathStep::Child(0)) if argument < 3 => {
                        let root = match argument {
                            0 => SelectedReceiveTraceInputRoot::NodeName,
                            1 => SelectedReceiveTraceInputRoot::FromOrUndefined,
                            2 => SelectedReceiveTraceInputRoot::Message,
                            _ => unreachable!("the receive head has exactly three arguments"),
                        };
                        (root, prefix + 1)
                    }
                    _ => return Err(SelectedReceiveTraceInputPathRejection::InvalidPath),
                }
            }
            SelectedTraceInputRole::SelfPid => (SelectedReceiveTraceInputRoot::SelfPid, 0),
            SelectedTraceInputRole::CallerMfa => (SelectedReceiveTraceInputRoot::CallerMfa, 0),
            SelectedTraceInputRole::ProcessDump => (SelectedReceiveTraceInputRoot::ProcessDump, 0),
        };
        Ok(Self {
            root,
            steps,
            nested_start,
        })
    }
}
