//! Bounded source-free input paths for parked call and receive trace programs.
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
    /// A tail of the observed argument list, including final nil.
    ArgumentList(usize),
    Argument(usize),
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
    call_arity: Option<usize>,
}

impl SelectedReceiveTraceInputPathClassifier {
    pub(crate) fn new(path: SelectedTraceInputPathId) -> Self {
        Self {
            current: path,
            steps: VecDeque::new(),
            terminal: false,
            call_arity: None,
        }
    }

    /// Classify a call argument list while leaving nested argument paths
    /// available to the exact resident lexical source.
    pub(crate) fn for_call(path: SelectedTraceInputPathId, arity: usize) -> Self {
        Self {
            call_arity: Some(arity),
            ..Self::new(path)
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
            let path = SelectedReceiveTraceInputPath::classify(role, steps, self.call_arity)?;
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
        call_arity: Option<usize>,
    ) -> Result<Self, SelectedReceiveTraceInputPathRejection> {
        let (root, nested_start) = match role {
            SelectedTraceInputRole::MatchedObject => {
                let arity = call_arity.unwrap_or(3);
                let mut argument = 0;
                let mut prefix = 0;
                while let Some(SelectedTraceInputPathStep::Child(1)) = steps.get(prefix) {
                    if argument == arity {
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
                    Some(SelectedTraceInputPathStep::Child(0)) if argument < arity => {
                        let root = if call_arity.is_some() {
                            SelectedReceiveTraceInputRoot::Argument(argument)
                        } else {
                            match argument {
                                0 => SelectedReceiveTraceInputRoot::NodeName,
                                1 => SelectedReceiveTraceInputRoot::FromOrUndefined,
                                2 => SelectedReceiveTraceInputRoot::Message,
                                _ => unreachable!("the receive head has exactly three arguments"),
                            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_arguments_preserve_nested_paths() {
        let steps = VecDeque::from([
            SelectedTraceInputPathStep::Child(1),
            SelectedTraceInputPathStep::Child(0),
            SelectedTraceInputPathStep::Child(2),
            SelectedTraceInputPathStep::Child(0),
        ]);
        let path = SelectedReceiveTraceInputPath::classify(
            SelectedTraceInputRole::MatchedObject,
            steps,
            Some(2),
        )
        .unwrap();
        assert_eq!(path.root(), SelectedReceiveTraceInputRoot::Argument(1));
        assert_eq!(
            path.nested_steps().collect::<Vec<_>>(),
            vec![
                SelectedTraceInputPathStep::Child(2),
                SelectedTraceInputPathStep::Child(0),
            ]
        );
    }

    #[test]
    fn call_final_nil_has_no_head_or_tail() {
        for child in [0, 1] {
            let steps = VecDeque::from([
                SelectedTraceInputPathStep::Child(1),
                SelectedTraceInputPathStep::Child(child),
            ]);
            assert!(matches!(
                SelectedReceiveTraceInputPath::classify(
                    SelectedTraceInputRole::MatchedObject,
                    steps,
                    Some(1),
                ),
                Err(SelectedReceiveTraceInputPathRejection::InvalidPath)
            ));
        }
        let path = SelectedReceiveTraceInputPath::classify(
            SelectedTraceInputRole::MatchedObject,
            VecDeque::from([SelectedTraceInputPathStep::Child(1)]),
            Some(1),
        )
        .unwrap();
        assert_eq!(path.root(), SelectedReceiveTraceInputRoot::ArgumentList(1));
    }
}
