//! Bounded assembly of the ETS evaluator's already validated expression recipes.

use super::{Failure, SourceCache, SourcePath, literal};
use dreamvm_ets::{
    SelectedTraceBodyOutcome, SelectedTraceCallOpcode as Call, SelectedTraceInputRole,
    SelectedTraceMatchEvaluationWorkspace as Workspace, SelectedTraceValueRecipeId as Recipe,
    SelectedTraceValueRecipeOpcode as Op,
};
use dreamvm_term::{
    CanonicalMapBuildBudget, OwnedTerm, OwnedTermExactCompareWorkspace,
    OwnedTermValueProjectionProgress, PreparedTermBuildPlan, RegionSetTermBuildRejection,
    SelectedTermBuildSession, SelectedTermBuildStep,
};
use erly_symbols::Atom;

pub(crate) struct Context<'a> {
    pub tracee: &'a dreamvm_term::Pid,
    pub caller: &'a Option<(Atom, Atom, u32)>,
    pub dump: &'a [u8],
    pub caller_line: &'a Option<super::super::ResidentStacktraceFrame>,
    pub stack_frames: &'a [super::super::ResidentStacktraceFrame],
}

struct Frame {
    recipe: Recipe,
    opcode: Op,
    values: Vec<Option<OwnedTerm>>,
    count: usize,
    next: usize,
    selected: usize,
    gathered: Vec<OwnedTerm>,
    gather_next: usize,
    boolean_result: Result<bool, ()>,
    map_keys: Vec<dreamvm_ets::SelectedTraceProgramNode>,
}

struct Projection {
    path: SourcePath,
    source: OwnedTerm,
    cursor: Option<OwnedTermExactCompareWorkspace>,
    ready: bool,
}

// Inline stages transfer exact projection and construction owners without an
// additional allocation when suspended expression work changes phase.
#[allow(clippy::large_enum_variant)]
enum Leaf {
    Literal {
        node: dreamvm_ets::SelectedTraceProgramNode,
        build: literal::LiteralBuild,
    },
    Projection(Projection),
    Compound {
        session: SelectedTermBuildSession,
        opcode: Op,
        sources: Vec<OwnedTerm>,
        next: usize,
        closed: bool,
        tail: bool,
        map_keys: Vec<dreamvm_ets::SelectedTraceProgramNode>,
        key_build: Option<literal::LiteralBuild>,
        key_ready: bool,
    },
}

#[allow(clippy::large_enum_variant)]
enum LeafTransfer {
    Literal {
        node: dreamvm_ets::SelectedTraceProgramNode,
        build: literal::LiteralBuildTransfer,
    },
    Projection(Projection),
    Compound {
        session: dreamvm_term::SelectedTermBuildSessionTransfer,
        opcode: Op,
        sources: Vec<OwnedTerm>,
        next: usize,
        closed: bool,
        tail: bool,
        map_keys: Vec<dreamvm_ets::SelectedTraceProgramNode>,
        key_build: Option<literal::LiteralBuildTransfer>,
        key_ready: bool,
    },
}

impl Leaf {
    fn into_transfer(self) -> LeafTransfer {
        match self {
            Self::Literal { node, build } => LeafTransfer::Literal {
                node,
                build: build.into_transfer(),
            },
            Self::Projection(projection) => LeafTransfer::Projection(projection),
            Self::Compound {
                session,
                opcode,
                sources,
                next,
                closed,
                tail,
                map_keys,
                key_build,
                key_ready,
            } => LeafTransfer::Compound {
                session: session.into_transfer(),
                opcode,
                sources,
                next,
                closed,
                tail,
                map_keys,
                key_build: key_build.map(literal::LiteralBuild::into_transfer),
                key_ready,
            },
        }
    }
}

impl LeafTransfer {
    fn restore(self) -> Leaf {
        match self {
            Self::Literal { node, build } => Leaf::Literal {
                node,
                build: build.restore(),
            },
            Self::Projection(projection) => Leaf::Projection(projection),
            Self::Compound {
                session,
                opcode,
                sources,
                next,
                closed,
                tail,
                map_keys,
                key_build,
                key_ready,
            } => Leaf::Compound {
                session: session.restore(),
                opcode,
                sources,
                next,
                closed,
                tail,
                map_keys,
                key_build: key_build.map(literal::LiteralBuildTransfer::restore),
                key_ready,
            },
        }
    }
}

pub(crate) struct OwnedBuild {
    pub sources: Vec<OwnedTerm>,
    pub plan: PreparedTermBuildPlan,
}

/// Inert exact custody of source-free expression progress.
pub(crate) struct OwnedBuildTransfer {
    pub sources: Vec<OwnedTerm>,
    pub plan: dreamvm_term::PreparedTermBuildPlanTransfer,
}

impl OwnedBuild {
    pub(crate) fn into_transfer(self) -> OwnedBuildTransfer {
        let Self { sources, plan } = self;
        let plan = plan.into_transfer();
        OwnedBuildTransfer { sources, plan }
    }
}

impl OwnedBuildTransfer {
    pub(crate) fn restore(self) -> OwnedBuild {
        let Self { sources, plan } = self;
        let plan = plan.restore();
        OwnedBuild { sources, plan }
    }
}

pub(crate) struct Primitive {
    pub opcode: Call,
    pub arguments: Vec<OwnedTerm>,
}

pub(super) enum Progress {
    Rejected {
        failure: Failure,
        work_charged: usize,
    },
    Pending {
        work_charged: usize,
        allocation_retry: bool,
    },
    Guard {
        work_charged: usize,
        matched: bool,
    },
    Body {
        work_charged: usize,
        outcome: SelectedTraceBodyOutcome,
        result: Option<OwnedTerm>,
    },
}

pub(super) struct Expression {
    body: bool,
    next: Option<Recipe>,
    frames: Vec<Frame>,
    returned: Option<OwnedTerm>,
    leaf: Option<Leaf>,
    build: Option<OwnedBuild>,
    build_taken: bool,
    virtual_projection: Option<SourcePath>,
    primitive: Option<Primitive>,
    primitive_taken: bool,
    failed_guard: bool,
    message: Option<OwnedTerm>,
    return_trace: bool,
    exception_trace: bool,
}

/// Inert exact custody of source-free expression progress.
pub(super) struct ExpressionTransfer {
    body: bool,
    next: Option<Recipe>,
    frames: Vec<Frame>,
    returned: Option<OwnedTerm>,
    leaf: Option<LeafTransfer>,
    build: Option<OwnedBuildTransfer>,
    build_taken: bool,
    virtual_projection: Option<SourcePath>,
    primitive: Option<Primitive>,
    primitive_taken: bool,
    failed_guard: bool,
    message: Option<OwnedTerm>,
    return_trace: bool,
    exception_trace: bool,
}

impl Expression {
    pub(super) fn into_transfer(self) -> ExpressionTransfer {
        let Self {
            body,
            next,
            frames,
            returned,
            leaf,
            build,
            build_taken,
            virtual_projection,
            primitive,
            primitive_taken,
            failed_guard,
            message,
            return_trace,
            exception_trace,
        } = self;
        let leaf = leaf.map(Leaf::into_transfer);
        let build = build.map(OwnedBuild::into_transfer);
        ExpressionTransfer {
            body,
            next,
            frames,
            returned,
            leaf,
            build,
            build_taken,
            virtual_projection,
            primitive,
            primitive_taken,
            failed_guard,
            message,
            return_trace,
            exception_trace,
        }
    }
}

impl ExpressionTransfer {
    pub(super) fn restore(self) -> Expression {
        let Self {
            body,
            next,
            frames,
            returned,
            leaf,
            build,
            build_taken,
            virtual_projection,
            primitive,
            primitive_taken,
            failed_guard,
            message,
            return_trace,
            exception_trace,
        } = self;
        let leaf = leaf.map(LeafTransfer::restore);
        let build = build.map(OwnedBuildTransfer::restore);
        Expression {
            body,
            next,
            frames,
            returned,
            leaf,
            build,
            build_taken,
            virtual_projection,
            primitive,
            primitive_taken,
            failed_guard,
            message,
            return_trace,
            exception_trace,
        }
    }
}

impl Expression {
    pub(super) fn new(recipe: Recipe, body: bool) -> Self {
        Self {
            body,
            next: Some(recipe),
            frames: Vec::new(),
            returned: None,
            leaf: None,
            build: None,
            build_taken: false,
            virtual_projection: None,
            primitive: None,
            primitive_taken: false,
            failed_guard: false,
            message: None,
            return_trace: false,
            exception_trace: false,
        }
    }

    pub(super) fn build_pending(&self) -> bool {
        self.build.is_some()
    }
    pub(super) fn take_build(&mut self) -> Option<OwnedBuild> {
        let build = self.build.take()?;
        self.build_taken = true;
        Some(build)
    }
    pub(super) fn restore_build(&mut self, build: OwnedBuild) -> Result<(), Failure> {
        if !self.build_taken || self.build.is_some() {
            return Err(Failure::Semantic);
        }
        self.build_taken = false;
        self.build = Some(build);
        Ok(())
    }
    pub(super) fn finish_build(&mut self, source: OwnedTerm) -> Result<(), Failure> {
        if !self.build_taken || self.build.is_some() {
            return Err(Failure::Semantic);
        }
        self.build_taken = false;
        if let Some(path) = self.virtual_projection.take() {
            self.leaf = Some(Leaf::Projection(Projection {
                path,
                source,
                cursor: None,
                ready: false,
            }));
        } else {
            self.returned = Some(source);
        }
        Ok(())
    }
    pub(super) fn projection_pending(&self) -> bool {
        matches!(
            self.leaf,
            Some(Leaf::Projection(Projection { ready: true, .. }))
        )
    }
    pub(super) fn finish_projection(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<bool, Failure> {
        let Some(Leaf::Projection(projection)) = self.leaf.as_mut() else {
            return Err(Failure::Semantic);
        };
        if !projection.ready {
            return Err(Failure::Semantic);
        }
        match projection
            .cursor
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish_value_projection(lease)
        {
            Ok(value) => {
                self.leaf = None;
                self.returned = Some(value);
                Ok(false)
            }
            Err(failure) if failure.is_storage_refusal() => Ok(true),
            Err(_) => Err(Failure::Semantic),
        }
    }
    pub(super) fn primitive_pending(&self) -> bool {
        self.primitive.is_some()
    }
    pub(super) fn primitive_argument_count(&self) -> Option<usize> {
        self.primitive
            .as_ref()
            .map(|primitive| primitive.arguments.len())
    }
    pub(super) fn take_primitive(&mut self) -> Option<Primitive> {
        let primitive = self.primitive.take()?;
        self.primitive_taken = true;
        Some(primitive)
    }
    pub(super) fn finish_primitive(
        &mut self,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), Failure> {
        if !self.primitive_taken || self.primitive.is_some() {
            return Err(Failure::Semantic);
        }
        self.primitive_taken = false;
        match result {
            Ok(value) => self.returned = Some(value),
            Err(()) => self.semantic_failure(),
        }
        Ok(())
    }
    fn semantic_failure(&mut self) {
        if self.body {
            self.returned = Some(OwnedTerm::portable_atom(Atom::known("EXIT")));
        } else {
            self.failed_guard = true;
        }
    }

    pub(super) fn resume(
        &mut self,
        workspace: &Workspace,
        source: &OwnedTerm,
        cache: &SourceCache,
        context: Context<'_>,
        budget: usize,
        table_predicate: bool,
    ) -> Result<Progress, Failure> {
        for charged in 0..budget {
            if self.failed_guard {
                return Ok(Progress::Guard {
                    work_charged: charged,
                    matched: false,
                });
            }
            if self.build_pending()
                || self.build_taken
                || self.primitive_pending()
                || self.primitive_taken
                || self.projection_pending()
            {
                return Ok(Progress::Pending {
                    work_charged: charged,
                    allocation_retry: false,
                });
            }
            let mut failed_step_work = 0;
            match self.step(workspace, source, cache, &context, &mut failed_step_work) {
                Ok(Some(value)) => {
                    if self.body {
                        if table_predicate {
                            if workspace.returns_table_value() {
                                return Ok(Progress::Body {
                                    work_charged: charged + 1,
                                    outcome: SelectedTraceBodyOutcome {
                                        emit: true,
                                        result_slot: Some(0),
                                        return_trace: false,
                                        exception_trace: false,
                                        silent: None,
                                        flag_actions: Vec::new().into_boxed_slice(),
                                    },
                                    result: Some(value),
                                });
                            }
                            // Table match programs return their final body value.
                            // Only the exact atom true requests select deletion.
                            return Ok(Progress::Body {
                                work_charged: charged + 1,
                                outcome: SelectedTraceBodyOutcome {
                                    emit: boolean(&value) == Some(true),
                                    result_slot: None,
                                    return_trace: false,
                                    exception_trace: false,
                                    silent: None,
                                    flag_actions: Vec::new().into_boxed_slice(),
                                },
                                result: None,
                            });
                        }
                        let emit = self.message.as_ref().and_then(boolean) != Some(false);
                        let result = self.message.take().filter(|value| boolean(value).is_none());
                        return Ok(Progress::Body {
                            work_charged: charged + 1,
                            outcome: SelectedTraceBodyOutcome {
                                emit,
                                result_slot: result.as_ref().map(|_| 0),
                                return_trace: self.return_trace,
                                exception_trace: self.exception_trace,
                                silent: None,
                                flag_actions: Vec::new().into_boxed_slice(),
                            },
                            result,
                        });
                    }
                    return Ok(Progress::Guard {
                        work_charged: charged + 1,
                        matched: boolean(&value) == Some(true),
                    });
                }
                Ok(None) => {}
                Err(Failure::Storage) => {
                    return Ok(Progress::Pending {
                        work_charged: charged + failed_step_work,
                        allocation_retry: true,
                    });
                }
                Err(failure) => {
                    return Ok(Progress::Rejected {
                        failure,
                        work_charged: charged + failed_step_work,
                    });
                }
            }
        }
        Ok(Progress::Pending {
            work_charged: budget,
            allocation_retry: false,
        })
    }

    fn step(
        &mut self,
        workspace: &Workspace,
        source: &OwnedTerm,
        cache: &SourceCache,
        context: &Context<'_>,
        failed_work: &mut usize,
    ) -> Result<Option<OwnedTerm>, Failure> {
        if let Some(leaf) = self.leaf.as_mut() {
            match leaf {
                Leaf::Literal { node, build } => match build.resume(1) {
                    Ok(literal::Progress::Pending { .. }) => {}
                    Ok(literal::Progress::Ready { plan, .. }) => {
                        self.build = Some(OwnedBuild {
                            sources: Vec::new(),
                            plan,
                        });
                        self.leaf = None;
                    }
                    Err((literal::Failure::RetainedStorage, work)) => {
                        *failed_work = work;
                        return Err(Failure::Storage);
                    }
                    Err((literal::Failure::Storage, work)) => {
                        *failed_work = work;
                        *build = literal::LiteralBuild::new(
                            workspace
                                .literal_cursor(*node)
                                .map_err(|_| Failure::Semantic)?,
                        );
                        return Err(Failure::Storage);
                    }
                    Err((failure, work)) => {
                        *failed_work = work;
                        return Err(match failure {
                            literal::Failure::Resource => Failure::Resource,
                            _ => Failure::Semantic,
                        });
                    }
                },
                Leaf::Projection(projection) => {
                    if !projection.path.complete {
                        projection.path.step(workspace, cache)?;
                    } else if projection.cursor.is_none() {
                        if !projection.path.matched {
                            let role = workspace
                                .input_path_root(projection.path.current)
                                .ok_or(Failure::Semantic)?;
                            let plan = virtual_plan(role, context)?;
                            projection.path.matched = true;
                            let current = projection.path.current;
                            self.virtual_projection = Some(std::mem::replace(
                                &mut projection.path,
                                SourcePath::new(current),
                            ));
                            self.build = Some(OwnedBuild {
                                sources: Vec::new(),
                                plan,
                            });
                            self.leaf = None;
                        } else {
                            let retained = projection
                                .path
                                .resolved
                                .take()
                                .unwrap_or_else(|| projection.source.clone());
                            projection.cursor =
                                Some(OwnedTermExactCompareWorkspace::for_value_projection(
                                    retained,
                                    std::mem::take(&mut projection.path.steps),
                                ));
                        }
                    } else {
                        match projection
                            .cursor
                            .as_mut()
                            .ok_or(Failure::Semantic)?
                            .resume_value_projection(1)
                        {
                            Ok(OwnedTermValueProjectionProgress::Pending { .. }) => {}
                            Ok(OwnedTermValueProjectionProgress::Ready { .. }) => {
                                projection.ready = true
                            }
                            Err(failure) => {
                                *failed_work = failure.work_charged;
                                return Err(if failure.is_storage_refusal() {
                                    Failure::Storage
                                } else {
                                    Failure::Semantic
                                });
                            }
                        }
                    }
                }
                Leaf::Compound {
                    session,
                    opcode,
                    sources,
                    next,
                    closed,
                    tail,
                    map_keys,
                    key_build,
                    key_ready,
                } => {
                    if *opcode == Op::Map && *next < sources.len() && !*key_ready {
                        if key_build.is_none() {
                            let node = *map_keys
                                .get(map_keys.len() - 1 - *next)
                                .ok_or(Failure::Semantic)?;
                            let retained =
                                core::mem::replace(session, SelectedTermBuildSession::new());
                            *key_build = Some(literal::LiteralBuild::with_session(
                                workspace
                                    .literal_cursor(node)
                                    .map_err(|_| Failure::Semantic)?,
                                retained,
                            ));
                        }
                        match key_build.as_mut().ok_or(Failure::Semantic)?.resume_child() {
                            Ok(Some(ready)) => {
                                *session = ready;
                                *key_build = None;
                                *key_ready = true;
                            }
                            Ok(None) => {}
                            Err((literal::Failure::RetainedStorage, work)) => {
                                *failed_work = work;
                                return Err(Failure::Storage);
                            }
                            Err((literal::Failure::Storage, work)) => {
                                *failed_work = work;
                                *key_build = None;
                                *session =
                                    SelectedTermBuildSession::with_source_root_count(sources.len());
                                *next = 0;
                                *key_ready = false;
                                return Err(Failure::Storage);
                            }
                            Err((failure, work)) => {
                                *failed_work = work;
                                return Err(match failure {
                                    literal::Failure::Resource => Failure::Resource,
                                    _ => Failure::Semantic,
                                });
                            }
                        }
                    } else if *next < sources.len() {
                        session
                            .apply_existing_source_root(*next)
                            .map_err(build_failure)?;
                        *next += 1;
                        *key_ready = false;
                    } else if *opcode == Op::AllVariables && !*tail {
                        session
                            .apply_bounded(SelectedTermBuildStep::Nil, 1)
                            .map_err(build_failure)?;
                        *tail = true;
                    } else if !*closed {
                        let instruction = match opcode {
                            Op::Tuple => SelectedTermBuildStep::Tuple(sources.len()),
                            Op::Cons => SelectedTermBuildStep::List(1),
                            Op::Map => SelectedTermBuildStep::Map {
                                pair_count: sources.len(),
                                budget: CanonicalMapBuildBudget::new(
                                    usize::MAX,
                                    usize::MAX,
                                    usize::MAX,
                                    usize::MAX,
                                ),
                            },
                            Op::AllVariables => SelectedTermBuildStep::List(sources.len()),
                            _ => return Err(Failure::Semantic),
                        };
                        match session.apply_bounded(instruction, 1) {
                            Ok(dreamvm_term::SelectedTermBuildProgress::Pending { .. }) => {}
                            Ok(dreamvm_term::SelectedTermBuildProgress::Complete { .. }) => {
                                *closed = true
                            }
                            Err(error) => {
                                *session =
                                    SelectedTermBuildSession::with_source_root_count(sources.len());
                                *next = 0;
                                *closed = false;
                                *tail = false;
                                *key_ready = false;
                                *key_build = None;
                                return Err(build_failure(error));
                            }
                        }
                    } else {
                        match session.finish_bounded(1) {
                            Ok((None, _)) => {}
                            Ok((Some(plan), _)) => {
                                self.build = Some(OwnedBuild {
                                    sources: std::mem::take(sources),
                                    plan,
                                });
                                self.leaf = None;
                            }
                            Err(error) => {
                                *session =
                                    SelectedTermBuildSession::with_source_root_count(sources.len());
                                *next = 0;
                                *closed = false;
                                *tail = false;
                                *key_ready = false;
                                *key_build = None;
                                return Err(build_failure(error));
                            }
                        }
                    }
                }
            }
            return Ok(None);
        }
        if let Some(value) = self.returned.take() {
            let Some(frame) = self.frames.last_mut() else {
                return Ok(Some(value));
            };
            frame.values[frame.selected] = Some(value);
            return Ok(None);
        }
        if let Some(recipe) = self.next {
            let view = workspace.value_recipe(recipe).ok_or(Failure::Semantic)?;
            match view.opcode {
                Op::PortableTrue => {
                    self.returned = Some(OwnedTerm::portable_atom(Atom::known("true")));
                    self.next = None;
                }
                Op::ProgramLiteral(node) => {
                    self.leaf = Some(Leaf::Literal {
                        node,
                        build: literal::LiteralBuild::new(
                            workspace
                                .literal_cursor(node)
                                .map_err(|_| Failure::Semantic)?,
                        ),
                    });
                    self.next = None;
                }
                Op::Input(path) => {
                    self.leaf = Some(Leaf::Projection(Projection {
                        path: SourcePath::new(path),
                        source: source.clone(),
                        cursor: None,
                        ready: false,
                    }));
                    self.next = None;
                }
                Op::InputRole(role) => {
                    self.build = Some(OwnedBuild {
                        sources: Vec::new(),
                        plan: virtual_plan(role, context)?,
                    });
                    self.next = None;
                }
                opcode => {
                    let count = if opcode == Op::AllVariables {
                        workspace.variable_slot_count()
                    } else {
                        view.operands.len()
                    };
                    self.frames.try_reserve(1).map_err(|_| Failure::Storage)?;
                    let mut values = Vec::new();
                    values
                        .try_reserve_exact(count)
                        .map_err(|_| Failure::Storage)?;
                    let mut gathered = Vec::new();
                    gathered
                        .try_reserve_exact(count)
                        .map_err(|_| Failure::Storage)?;
                    self.frames.push(Frame {
                        recipe,
                        opcode,
                        values,
                        count,
                        next: 0,
                        selected: 0,
                        gathered,
                        gather_next: 0,
                        boolean_result: Ok(opcode == Op::Call(Call::And)),
                        map_keys: Vec::new(),
                    });
                    self.next = None;
                }
            }
            return Ok(None);
        }
        let frame = self.frames.last_mut().ok_or(Failure::Semantic)?;
        if frame.values.len() < frame.count {
            frame.values.push(None);
            return Ok(None);
        }
        if frame.next < frame.count {
            if frame.opcode == Op::AllVariables {
                let index = frame.next;
                frame.next += 1;
                frame.selected = index;
                if let Some(path) = workspace.variable_input_path_at_slot(index) {
                    self.leaf = Some(Leaf::Projection(Projection {
                        path: SourcePath::new(path),
                        source: source.clone(),
                        cursor: None,
                        ready: false,
                    }));
                }
                return Ok(None);
            }
            let forward = matches!(
                frame.opcode,
                Op::Sequence | Op::Cons | Op::Call(Call::AndAlso | Call::OrElse)
            );
            if matches!(frame.opcode, Op::Call(Call::AndAlso | Call::OrElse)) && frame.next > 0 {
                let previous = frame.values[frame.next - 1]
                    .as_ref()
                    .ok_or(Failure::Semantic)?;
                match boolean(previous) {
                    Some(value)
                        if (frame.opcode == Op::Call(Call::AndAlso) && !value)
                            || (frame.opcode == Op::Call(Call::OrElse) && value) =>
                    {
                        let value = frame.values[frame.next - 1]
                            .take()
                            .ok_or(Failure::Semantic)?;
                        self.frames.pop();
                        self.returned = Some(value);
                        return Ok(None);
                    }
                    Some(_) => {}
                    None => {
                        self.frames.pop();
                        self.semantic_failure();
                        return Ok(None);
                    }
                }
            }
            let index = if forward {
                frame.next
            } else if frame.opcode == Op::Map {
                let pairs = frame.count / 2;
                if frame.next < pairs {
                    2 * (pairs - 1 - frame.next) + 1
                } else {
                    2 * (frame.count - 1 - frame.next)
                }
            } else {
                frame.count - 1 - frame.next
            };
            let view = workspace
                .value_recipe(frame.recipe)
                .ok_or(Failure::Semantic)?;
            let operand = *view.operands.get(index).ok_or(Failure::Semantic)?;
            if frame.opcode == Op::Map && index % 2 == 0 {
                let key = workspace.value_recipe(operand).ok_or(Failure::Semantic)?;
                let Op::ProgramLiteral(node) = key.opcode else {
                    return Err(Failure::Semantic);
                };
                frame
                    .map_keys
                    .try_reserve(1)
                    .map_err(|_| Failure::Storage)?;
                frame.map_keys.push(node);
                frame.next += 1;
                return Ok(None);
            }
            self.next = Some(operand);
            frame.selected = index;
            frame.next += 1;
            return Ok(None);
        }
        if frame.gather_next < frame.count {
            if let Some(value) = frame.values[frame.gather_next].take() {
                match frame.opcode {
                    Op::Call(Call::And | Call::Or) => {
                        frame.boolean_result = match (frame.boolean_result, boolean(&value)) {
                            (Ok(previous), Some(value)) => {
                                Ok(if frame.opcode == Op::Call(Call::And) {
                                    previous && value
                                } else {
                                    previous || value
                                })
                            }
                            _ => Err(()),
                        };
                    }
                    Op::Sequence | Op::Call(Call::AndAlso | Call::OrElse) => {
                        frame.gathered.clear();
                        frame.gathered.push(value);
                    }
                    _ => frame.gathered.push(value),
                }
            } else if frame.opcode != Op::AllVariables
                && !(frame.opcode == Op::Map && frame.gather_next % 2 == 0)
            {
                return Err(Failure::Semantic);
            }
            frame.gather_next += 1;
            return Ok(None);
        }
        let frame = self.frames.pop().ok_or(Failure::Semantic)?;
        match frame.opcode {
            Op::Tuple | Op::Cons | Op::Map | Op::AllVariables => {
                self.leaf = Some(Leaf::Compound {
                    session: SelectedTermBuildSession::with_source_root_count(frame.gathered.len()),
                    opcode: frame.opcode,
                    sources: frame.gathered,
                    next: 0,
                    closed: false,
                    tail: false,
                    map_keys: frame.map_keys,
                    key_build: None,
                    key_ready: false,
                });
            }
            Op::Sequence | Op::Call(Call::AndAlso | Call::OrElse) => {
                self.returned = Some(
                    frame
                        .gathered
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("true"))),
                );
            }
            Op::Call(Call::And | Call::Or) => {
                let Ok(result) = frame.boolean_result else {
                    self.semantic_failure();
                    return Ok(None);
                };
                self.returned = Some(OwnedTerm::portable_atom(Atom::known(if result {
                    "true"
                } else {
                    "false"
                })));
            }
            Op::CallerLine | Op::CurrentStacktrace { .. } if frame.gathered.is_empty() => {
                self.build = Some(OwnedBuild {
                    sources: Vec::new(),
                    plan: frame_metadata_plan(frame.opcode, context)?,
                });
            }
            Op::Call(Call::SelfPid | Call::Caller | Call::ProcessDump)
                if frame.gathered.is_empty() =>
            {
                let role = match frame.opcode {
                    Op::Call(Call::SelfPid) => SelectedTraceInputRole::SelfPid,
                    Op::Call(Call::Caller) => SelectedTraceInputRole::CallerMfa,
                    Op::Call(Call::ProcessDump) => SelectedTraceInputRole::ProcessDump,
                    _ => unreachable!("virtual call metadata selected its exact role"),
                };
                self.build = Some(OwnedBuild {
                    sources: Vec::new(),
                    plan: virtual_plan(role, context)?,
                });
            }
            Op::Call(Call::ReturnTrace) if frame.gathered.is_empty() => {
                self.return_trace = true;
                self.returned = Some(OwnedTerm::portable_atom(Atom::known("true")));
            }
            Op::Call(Call::ExceptionTrace) if frame.gathered.is_empty() => {
                self.exception_trace = true;
                self.return_trace = true;
                self.returned = Some(OwnedTerm::portable_atom(Atom::known("true")));
            }
            Op::Call(Call::Message) if frame.gathered.len() == 1 => {
                self.message = frame.gathered.into_iter().next();
                self.returned = Some(OwnedTerm::portable_atom(Atom::known("true")));
            }
            Op::Call(opcode) => {
                self.primitive = Some(Primitive {
                    opcode,
                    arguments: frame.gathered,
                })
            }
            _ => return Err(Failure::Semantic),
        }
        Ok(None)
    }
}

fn boolean(value: &OwnedTerm) -> Option<bool> {
    match value.as_portable_atom()?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_ets::{
        SelectedTraceMatchCompileProgress as Compile,
        SelectedTraceMatchEvaluationProgress as Evaluate,
        SelectedTraceSemanticOperation,
        SelectedTraceValueRecipeOpcode,
        SelectedTraceValueShape,
    };

    #[test]
    fn short_circuit_moves_deciding_boolean_before_frame_pop() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let atoms = dreamvm_atom_table::AtomTable::default();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let wildcard = builder.atom(Atom::known("_"))?;
            let nil = builder.nil()?;
            let andalso = builder.atom(Atom::known("andalso"))?;
            let orelse = builder.atom(Atom::known("orelse"))?;
            let false_atom = builder.atom(Atom::known("false"))?;
            let true_atom = builder.atom(Atom::known("true"))?;
            let andalso_expr = builder.tuple(&[andalso, false_atom, true_atom])?;
            let orelse_expr = builder.tuple(&[orelse, true_atom, false_atom])?;
            let body_tail = builder.cons(orelse_expr, nil)?;
            let body = builder.cons(andalso_expr, body_tail)?;
            let clause = builder.tuple(&[wildcard, nil, body])?;
            let source = builder.cons(clause, nil)?;
            builder.select_result(source)
        })
        .unwrap();
        let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            &lease,
            plan,
            |atom: Atom| atoms.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);

        let mut compiler = dreamvm_ets::SelectedTraceMatchCompileWorkspace::new_ets_match_spec(
            source,
        );
        let program = loop {
            match compiler.resume(64).unwrap() {
                Compile::Pending { .. } => {}
                Compile::NeedSourceBuild { .. } => {
                    let plan = compiler.take_source_build().unwrap();
                    let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        &lease,
                        plan,
                        |atom: Atom| atoms.intern(atom.as_str()),
                    )
                    .unwrap();
                    assert!(!incident);
                    compiler.finish_source_build(source).unwrap();
                }
                Compile::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                Compile::Ready { program, .. } => break program,
            }
        };

        let mut workspace = Workspace::new_ets_select(program);
        let body_recipe = loop {
            match workspace.resume(64).unwrap() {
                Evaluate::Pending { .. } => {}
                Evaluate::NeedCapacity { required, .. } => {
                    workspace.reserve_capacity(required).unwrap();
                }
                Evaluate::NeedSemantic { request, .. } => {
                    let operation = request.operation();
                    if let SelectedTraceSemanticOperation::EvaluateBody { recipe } = operation {
                        break recipe;
                    }
                    let reply = match operation {
                        SelectedTraceSemanticOperation::Describe { .. } => request
                            .reply_shape(SelectedTraceValueShape::NonContainer),
                        _ => request.reply_boolean(true),
                    };
                    workspace.accept_reply(reply).unwrap();
                }
                Evaluate::Ready { .. } => {
                    panic!("the test body must expose its expression recipes")
                }
            }
        };
        let body = workspace.value_recipe(body_recipe).unwrap();
        assert_eq!(body.opcode, Op::Sequence);
        assert_eq!(body.operands.len(), 2);
        let andalso_recipe = body.operands[0];
        let orelse_recipe = body.operands[1];
        assert_eq!(
            workspace.value_recipe(andalso_recipe).unwrap().opcode,
            SelectedTraceValueRecipeOpcode::Call(Call::AndAlso)
        );
        assert_eq!(
            workspace.value_recipe(orelse_recipe).unwrap().opcode,
            SelectedTraceValueRecipeOpcode::Call(Call::OrElse)
        );

        let tracee = domain.mint_pid(1, 0).unwrap();
        let caller = None;
        let caller_line = None;
        let context = Context {
            tracee: &tracee,
            caller: &caller,
            dump: &[],
            caller_line: &caller_line,
            stack_frames: &[],
        };
        let source = OwnedTerm::portable_nil();
        let cache = SourceCache::default();
        for (recipe, opcode, atom, expected) in [
            (andalso_recipe, Call::AndAlso, "false", false),
            (orelse_recipe, Call::OrElse, "true", true),
        ] {
            let mut expression = Expression::new(recipe, false);
            expression.next = None;
            expression.frames.push(Frame {
                recipe,
                opcode: Op::Call(opcode),
                values: vec![Some(OwnedTerm::portable_atom(Atom::known(atom))), None],
                count: 2,
                next: 1,
                selected: 0,
                gathered: Vec::new(),
                gather_next: 0,
                boolean_result: Ok(expected),
                map_keys: Vec::new(),
            });
            let mut failed_work = 0;
            assert!(expression
                .step(&workspace, &source, &cache, &context, &mut failed_work)
                .unwrap()
                .is_none());
            assert!(expression.frames.is_empty());
            assert_eq!(
                expression.returned.as_ref().and_then(boolean),
                Some(expected)
            );
            let returned = expression
                .step(&workspace, &source, &cache, &context, &mut failed_work)
                .unwrap()
                .expect("the deciding Boolean is returned after its frame is popped");
            assert_eq!(boolean(&returned), Some(expected));
        }
    }
}
fn build_failure(error: RegionSetTermBuildRejection) -> Failure {
    match error {
        RegionSetTermBuildRejection::Allocation => Failure::Storage,
        RegionSetTermBuildRejection::Capacity => Failure::Resource,
        _ => Failure::Semantic,
    }
}
fn virtual_plan(
    role: SelectedTraceInputRole,
    context: &Context<'_>,
) -> Result<PreparedTermBuildPlan, Failure> {
    PreparedTermBuildPlan::build(0, |builder, _| {
        let value = match role {
            SelectedTraceInputRole::SelfPid => builder.pid(context.tracee.clone())?,
            SelectedTraceInputRole::CallerMfa => match context.caller {
                Some((module, function, arity)) => {
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let arity = builder.small(i64::from(*arity))?;
                    builder.tuple(&[module, function, arity])?
                }
                None => builder.atom(Atom::known("undefined"))?,
            },
            SelectedTraceInputRole::ProcessDump => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(context.dump.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                bytes.extend_from_slice(context.dump);
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        builder.select_result(value)
    })
    .map_err(build_failure)
}

fn frame_metadata_plan(
    opcode: Op,
    context: &Context<'_>,
) -> Result<PreparedTermBuildPlan, Failure> {
    PreparedTermBuildPlan::build(0, |builder, _| {
        let result = match opcode {
            Op::CallerLine => match context.caller_line {
                Some(frame) => {
                    let module = builder.atom(frame.module.clone())?;
                    let function = builder.atom(frame.function.clone())?;
                    let arity = builder.small(frame.arity)?;
                    let location = match &frame.file {
                        Some(file) => {
                            let file = frame_file_charlist(builder, file)?;
                            let line = builder.small(i64::from(frame.line))?;
                            builder.tuple(&[file, line])?
                        }
                        None => builder.atom(Atom::known("undefined"))?,
                    };
                    builder.tuple(&[module, function, arity, location])?
                }
                None => builder.atom(Atom::known("undefined"))?,
            },
            Op::CurrentStacktrace { depth } => {
                let mut list = builder.nil()?;
                for frame in context.stack_frames.iter().take(depth).rev() {
                    let module = builder.atom(frame.module.clone())?;
                    let function = builder.atom(frame.function.clone())?;
                    let arity = builder.small(frame.arity)?;
                    let mut location = builder.nil()?;
                    if let Some(file) = &frame.file {
                        let file = frame_file_charlist(builder, file)?;
                        let file_key = builder.atom(Atom::known("file"))?;
                        let file = builder.tuple(&[file_key, file])?;
                        let line = builder.small(i64::from(frame.line))?;
                        let line_key = builder.atom(Atom::known("line"))?;
                        let line = builder.tuple(&[line_key, line])?;
                        location = builder.cons(line, location)?;
                        location = builder.cons(file, location)?;
                    }
                    let frame = builder.tuple(&[module, function, arity, location])?;
                    list = builder.cons(frame, list)?;
                }
                list
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        builder.select_result(result)
    })
    .map_err(build_failure)
}

fn frame_file_charlist<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    file: &str,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for character in file.chars().rev() {
        let value = builder.small(i64::from(u32::from(character)))?;
        list = builder.cons(value, list)?;
    }
    Ok(list)
}
