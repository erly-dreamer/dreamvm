//! Match specifications: OTP's compiler checks, the compiled program and its
//! evaluator, for ETS (`Table`) and tracing (`Trace`) alike.
//!
//! [`lint`] ports the compiler's checks and messages from OTP's
//! `erl_db_util.c` and reads the spec where it sits in the process heap.
//! [`CompiledMatchSpec`] and [`CompiledTraceMatchSpec`] compile a spec that
//! passed them and run it against an ETS object or a trace event's arguments
//! without copying the subject. [`test()`] is `erlang:match_spec_test/3`.

mod bif;
mod compile;
pub mod lint;
mod run;

use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable, RawWord, TAG_CONS, TAG_TUPLE};

pub use lint::{Dialect, LintError, Permissions};

use crate::ets_full::{DetachedRow, TermSource};
use crate::region::{HeapErr, HeapMut};
use compile::{Clause, Pat, Program};
use run::{Matched, Mode, Run, Scratch, Stop};

/// What a match spec reads from the process it runs in.
pub trait Host {
    /// `self()`.
    fn self_pid(&self) -> RawWord;
    /// Atom of this node's name, as `node()` answers.
    fn node(&self) -> u32;
    /// Atom of the name of the node in `slot` of the node table, for `node/1`
    /// of an identifier that is not local.
    fn remote_node(&self, _slot: u32) -> Option<u32> {
        None
    }
    /// The calling process's sequential trace token, if it has one.
    fn seq_token(&self) -> Option<SeqToken> {
        None
    }
    /// Writes `text` as `erlang:display/1` does.
    fn display(&self, _text: &[u8]) {}
    /// `{caller}`: module, function and arity of the traced call's caller.
    fn caller(&self) -> Option<(u32, u32, u32)> {
        None
    }
    /// Makes a trace-flag change in the trace session the spec runs for, as
    /// `db_prog_match` does.
    fn change_trace(&self, _change: TraceChange<'_>) -> TraceAnswer {
        TraceAnswer::Unsupported
    }
}

/// A host's answer to a [`TraceChange`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceAnswer {
    /// The action's value: whether anything changed.
    Value(bool),
    /// OTP's `FAIL_TERM`, the atom `'EXIT'`.
    Fail,
    /// The host cannot change trace flags; `match_spec_test/3` raises `notsup`.
    Unsupported,
}

/// An item of a `{trace, Disable, Enable}` flag list, as `erts_trace_flags` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceFlagItem {
    /// A flag name `erts_trace_flag2bit` knows.
    Flag(u32),
    /// `{tracer, PidOrPort}`, or `{tracer, erl_tracer, PidOrPort}`, which sends to that
    /// process or port the same way.
    Tracer(RawWord),
}

/// A trace-flag change a match specification makes.
#[derive(Clone, Copy, Debug)]
pub enum TraceChange<'a> {
    /// `{enable_trace, [Tracee,] Flag}` or `{disable_trace, [Tracee,] Flag}`.
    Flag {
        enable: bool,
        tracee: Option<RawWord>,
        flag: u32,
    },
    /// `{trace, [Tracee,] Disable, Enable}`.
    Trace {
        tracee: Option<RawWord>,
        disable: &'a [TraceFlagItem],
        enable: &'a [TraceFlagItem],
    },
    /// `{silent, true}` or `{silent, false}`.
    Silent(bool),
}

/// The parts of a sequential trace token a match spec reads.
#[derive(Clone, Debug)]
pub struct SeqToken {
    /// The label, a word of the heap the spec runs with.
    pub label: RawWord,
    pub last_count: i64,
    pub serial: i64,
    /// Names of the trace flags that are on.
    pub flags: Vec<&'static str>,
}

/// A process that only has an identity: enough for ETS specs.
pub struct LocalProcess {
    pub self_pid: RawWord,
    /// Atom of this node's name.
    pub node: u32,
}

impl Host for LocalProcess {
    fn self_pid(&self) -> RawWord {
        self.self_pid
    }

    fn node(&self) -> u32 {
        self.node
    }
}

/// A compiled `ets`/`dets` match specification.
pub struct CompiledMatchSpec {
    program: Program,
}

/// Per-scan evaluation state of a [`CompiledMatchSpec`]: one bindings buffer,
/// reset for each clause, and the scratch area for built values.
pub struct ScanState {
    bindings: Vec<RawWord>,
    scratch: Scratch,
}

impl ScanState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            bindings: Vec::new(),
            scratch: Scratch::new(),
        }
    }
}

impl Default for ScanState {
    fn default() -> Self {
        Self::new()
    }
}

/// A row a table spec matched: the value its body produced, in the scan's
/// scratch area until the next row runs.
pub struct RowMatch {
    value: RawWord,
}

impl CompiledMatchSpec {
    /// Compiles an OTP match spec `[{Head, [Guard...], [Body...]}]` from `heap`.
    ///
    /// # Errors
    /// `BadArg` when OTP's checks reject the spec, `SystemLimit` when it nests too
    /// deep.
    pub fn compile_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        spec: RawWord,
    ) -> Result<Self, HeapErr> {
        let spec =
            lint::lint(heap, atoms, spec, Dialect::Table, Permissions::CALL).map_err(lint_error)?;
        Ok(Self {
            program: compile::compile(heap, atoms, spec, Dialect::Table)?,
        })
    }

    /// Compiles `ets:match_object(Tab, Pattern)` as `[{Pattern, [], ['$_']}]`.
    ///
    /// # Errors
    /// `BadArg` when the pattern cannot be compiled.
    pub fn compile_match_object_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        pattern: RawWord,
    ) -> Result<Self, HeapErr> {
        Ok(Self {
            program: compile::compile_match_object(heap, atoms, pattern)?,
        })
    }

    /// The constants the spec's code refers to.
    pub(crate) fn consts(&self) -> &DetachedRow {
        &self.program.consts
    }

    /// The key a single-clause spec's tuple head fixes at `keypos_1based`.
    pub(crate) fn single_literal_key_at(&self, keypos_1based: usize) -> Option<RawWord> {
        let [
            Clause {
                head: Pat::Tuple(elems),
                ..
            },
        ] = &self.program.clauses[..]
        else {
            return None;
        };
        match elems.get(keypos_1based.checked_sub(1)?)? {
            Pat::Literal(w) => Some(*w),
            Pat::Nil => Some(RawWord::nil()),
            _ => None,
        }
    }

    /// Runs the spec over `row`. A spec that does something DREAM cannot do in a
    /// table scan does not match.
    pub(crate) fn run_row(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> Option<RowMatch> {
        state.scratch.clear();
        let run = Run {
            program: &self.program,
            dialect: Dialect::Table,
            mode: Mode::Live,
            row,
            atoms,
            host,
            seq_token: None,
        };
        let matched = run
            .first_match(&mut state.bindings, &mut state.scratch)
            .ok()??;
        Some(RowMatch {
            value: matched.value,
        })
    }

    /// Whether the body of a matched row produced `true` (`select_count`, `select_delete`).
    pub(crate) fn is_true(m: &RowMatch) -> bool {
        m.value == RawWord::atom(ATOM_TRUE)
    }

    /// Evaluates whether `row` matches and produces `true` (`0` heap/scratch words on structured specs).
    #[inline]
    pub(crate) fn matches_true(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> bool {
        if let Some(res) = run::try_fast_matches_true(&self.program, row, atoms) {
            return res;
        }
        self.run_row(row, state, atoms, host)
            .is_some_and(|m| Self::is_true(&m))
    }

    /// Evaluates `row` and materializes a matched body directly onto `heap` (`0` `Scratch` staging on structured specs).
    #[inline]
    pub(crate) fn eval_to_heap(
        &self,
        row: &DetachedRow,
        state: &mut ScanState,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        heap: &mut HeapMut<'_>,
    ) -> Option<RawWord> {
        if let Some(res) = run::try_fast_eval_to_heap(&self.program, row, atoms, heap) {
            return res;
        }
        let m = self.run_row(row, state, atoms, host)?;
        Some(self.value_to_heap(row, state, &m, heap))
    }

    /// Copies a matched row's body value into `heap`.
    pub(crate) fn value_to_heap(
        &self,
        row: &DetachedRow,
        state: &ScanState,
        m: &RowMatch,
        heap: &mut HeapMut<'_>,
    ) -> RawWord {
        run::copy_out(row, &self.program, &state.scratch, m.value, heap)
    }
}

/// What a trace event's spec decided.
#[derive(Clone, Copy, Debug, Default)]
pub struct TraceMatchOutcome {
    pub matched: bool,
    /// The last `{message, false}`: the event is not reported.
    pub suppress_call: bool,
    /// `{return_trace}`, or `{exception_trace}`, which implies it.
    pub return_trace: bool,
    pub exception_trace: bool,
    /// The last `{message, X}` other than `true` and `false`, in the event's heap.
    pub message: Option<RawWord>,
}

/// A compiled `erlang:trace_pattern/2,3` match specification.
pub struct CompiledTraceMatchSpec {
    program: Program,
}

impl CompiledTraceMatchSpec {
    /// Unconditional `[{'_', [], []}]` trace pattern (`MatchSpec = true`).
    #[must_use]
    pub fn compile_all_true() -> Self {
        Self {
            program: Program::without_constants(
                vec![Clause::new(
                    Pat::Wildcard,
                    Vec::new(),
                    Vec::new(),
                    Dialect::Trace,
                )],
                0,
            ),
        }
    }

    /// Compiles a trace match spec for an event that allows `permissions`.
    ///
    /// # Errors
    /// `BadArg` when OTP's checks reject the spec, `SystemLimit` when it nests too
    /// deep.
    pub fn compile_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        spec: RawWord,
        permissions: Permissions,
    ) -> Result<Self, HeapErr> {
        let spec =
            lint::lint(heap, atoms, spec, Dialect::Trace, permissions).map_err(lint_error)?;
        Ok(Self {
            program: compile::compile(heap, atoms, spec, Dialect::Trace)?,
        })
    }

    /// Evaluates the spec against a traced event's argument list `args` in `heap`.
    /// A spec that does something DREAM cannot do in a trace event lets the event
    /// through as plain `true` would.
    pub fn evaluate(
        &self,
        args: RawWord,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
    ) -> TraceMatchOutcome {
        let Ok(row) = DetachedRow::from_heap_mut(heap, args) else {
            return TraceMatchOutcome::default();
        };
        let mut scratch = Scratch::new();
        let matched = match run_trace(
            &self.program,
            Mode::Live,
            &row,
            heap,
            atoms,
            host,
            &mut scratch,
        ) {
            Ok(Some(m)) => m,
            Ok(None) => return TraceMatchOutcome::default(),
            Err(_) => {
                return TraceMatchOutcome {
                    matched: true,
                    ..TraceMatchOutcome::default()
                };
            }
        };
        let mut out = TraceMatchOutcome {
            matched: true,
            return_trace: matched.return_trace || matched.exception_trace,
            exception_trace: matched.exception_trace,
            ..TraceMatchOutcome::default()
        };
        if matched.value == RawWord::atom(ATOM_FALSE) {
            out.suppress_call = true;
        } else if matched.value != RawWord::atom(ATOM_TRUE) {
            out.message = Some(run::copy_out(
                &row,
                &self.program,
                &scratch,
                matched.value,
                heap,
            ));
        }
        out
    }
}

fn run_trace(
    program: &Program,
    mode: Mode,
    row: &DetachedRow,
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    host: &dyn Host,
    scratch: &mut Scratch,
) -> Result<Option<Matched>, Stop> {
    let seq_token = match host.seq_token() {
        Some(mut token) => {
            token.label = run::copy_in(heap, scratch, token.label)
                .map_err(|_| Stop::Unsupported("a sequential trace label"))?;
            Some(token)
        }
        None => None,
    };
    let run = Run {
        program,
        dialect: Dialect::Trace,
        mode,
        row,
        atoms,
        host,
        seq_token,
    };
    run.first_match(&mut Vec::new(), scratch)
}

fn lint_error(error: LintError) -> HeapErr {
    match error {
        LintError::Diagnostics(_) => HeapErr::BadArg,
        LintError::SystemLimit => HeapErr::SystemLimit,
    }
}

/// What a failed `erlang:match_spec_test/3` call raises.
#[derive(Debug, PartialEq, Eq)]
pub enum TestError {
    /// `error:badarg`.
    BadArg,
    /// `error:system_limit`.
    SystemLimit,
    /// `error:notsup`: the spec does something DREAM cannot do here.
    Unsupported(&'static str),
}

/// `erlang:match_spec_test(Against, Spec, Type)` for the process `host`: lints
/// `spec`, runs it against `against` (an object, or a trace event's argument
/// list) and allocates `{ok, Result, Flags, Warnings}` or `{error, Errors}` in
/// `heap`.
///
/// # Errors
/// [`TestError`] for what OTP raises, and for what DREAM cannot run.
pub fn test(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    host: &dyn Host,
    against: RawWord,
    spec: RawWord,
    kind: RawWord,
) -> Result<RawWord, TestError> {
    let dialect = match kind.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("trace") => Dialect::Trace,
        Some("table") => Dialect::Table,
        _ => return Err(TestError::BadArg),
    };
    // A trace event's arguments are a list; whatever ends an improper one is ignored.
    let subject = if dialect == Dialect::Trace {
        if !against.is_nil() && heap.ptr_tag(against) != Some(TAG_CONS) {
            return Err(TestError::BadArg);
        }
        let (items, _) = list_items(&*heap, against);
        let mut list = RawWord::nil();
        for &item in items.iter().rev() {
            list = heap.alloc_cons(item, list);
        }
        list
    } else {
        against
    };
    let spec = match lint::lint(heap, atoms, spec, dialect, Permissions::CALL) {
        Ok(spec) => spec,
        Err(LintError::SystemLimit) => return Err(TestError::SystemLimit),
        Err(LintError::Diagnostics(messages)) => return Ok(error_tuple(heap, atoms, &messages)),
    };
    let program = compile::compile(heap, atoms, spec, dialect).map_err(|e| match e {
        HeapErr::SystemLimit => TestError::SystemLimit,
        _ => TestError::BadArg,
    })?;
    let row = DetachedRow::from_heap_mut(heap, subject).map_err(|_| TestError::BadArg)?;
    let mut scratch = Scratch::new();
    let matched = match dialect {
        Dialect::Trace => run_trace(
            &program,
            Mode::Test,
            &row,
            heap,
            Some(atoms),
            host,
            &mut scratch,
        ),
        Dialect::Table => Run {
            program: &program,
            dialect,
            mode: Mode::Test,
            row: &row,
            atoms: Some(atoms),
            host,
            seq_token: None,
        }
        .first_match(&mut Vec::new(), &mut scratch),
    }
    .map_err(|stop| match stop {
        Stop::Unsupported(what) => TestError::Unsupported(what),
        Stop::Fail => TestError::BadArg,
    })?;
    let (value, mut flags) = match &matched {
        Some(m) => (
            run::copy_out(&row, &program, &scratch, m.value, heap),
            Vec::new(),
        ),
        None => (RawWord::atom(ATOM_FALSE), Vec::new()),
    };
    if let Some(m) = &matched {
        if m.return_trace {
            flags.push(RawWord::atom(atoms.intern("return_trace")));
        }
        if m.exception_trace {
            flags.push(RawWord::atom(atoms.intern("exception_trace")));
        }
    }
    let mut flag_list = RawWord::nil();
    for &f in flags.iter().rev() {
        flag_list = heap.alloc_cons(f, flag_list);
    }
    // OTP 29 raises no warnings.
    Ok(heap.alloc_tuple(&[
        RawWord::atom(atoms.intern("ok")),
        value,
        flag_list,
        RawWord::nil(),
    ]))
}

/// `{error, [{error, Message}, ...]}`.
fn error_tuple(heap: &mut HeapMut<'_>, atoms: &AtomTable, messages: &[Vec<u8>]) -> RawWord {
    let error = RawWord::atom(atoms.intern("error"));
    let mut list = RawWord::nil();
    for message in messages.iter().rev() {
        let mut text = RawWord::nil();
        for &b in message.iter().rev() {
            text = heap.alloc_cons(RawWord::small(i64::from(b)), text);
        }
        let entry = heap.alloc_tuple(&[error, text]);
        list = heap.alloc_cons(entry, list);
    }
    heap.alloc_tuple(&[error, list])
}

/// The elements of the tuple at `w`.
pub(crate) fn tuple_elems<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<Vec<RawWord>> {
    if w.0 == RawWord::EMPTY_TUPLE.0 {
        return Some(Vec::new());
    }
    let tail = src.object_tail(w, TAG_TUPLE)?;
    let arity = RawWord::header_payload(tail.first()?.0);
    tail.get(1..=arity).map(<[RawWord]>::to_vec)
}

/// The elements of the list at `w`, and whatever ends it.
pub(crate) fn list_items<'a, S: TermSource<'a>>(src: S, w: RawWord) -> (Vec<RawWord>, RawWord) {
    let mut items = Vec::new();
    let mut cur = w;
    while let Some(cell) = src.object_tail(cur, TAG_CONS).and_then(|c| c.get(..2)) {
        items.push(cell[0]);
        cur = cell[1];
    }
    (items, cur)
}
