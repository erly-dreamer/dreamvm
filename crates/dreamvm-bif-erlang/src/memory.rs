//! Selected memory result construction from one complete per-VM snapshot.
//!
//! OTP checks the top-level shape of memory/1 before allocator availability,
//! and checks categories only after obtaining a snapshot. The selected VM
//! snapshot uses live process and atom block extents for their allocated and
//! used fields, without a separate fixed-process pool or atom text arena.
//! Ordinary runtime paths report notsup until global observation and complete
//! allocating-context coverage are qualified.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMemoryRecord, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{LexicalTermClass, RegionSetTermBuildRejection};
use erly_symbols::Atom;

const CATEGORIES: [&str; 9] = [
    "total",
    "processes",
    "processes_used",
    "system",
    "atom",
    "atom_used",
    "binary",
    "code",
    "ets",
];
const CHUNK: usize = 64;
const CELLS_PER_SLICE: usize = 256;

fn category(name: &str) -> Option<usize> {
    CATEGORIES.iter().position(|candidate| *candidate == name)
}

fn value(record: YieldingMemoryRecord, index: usize) -> u64 {
    match index {
        0 => record.total,
        1 => record.processes,
        2 => record.processes_used,
        3 => record.system,
        4 => record.atom,
        5 => record.atom_used,
        6 => record.binary,
        7 => record.code,
        8 => record.ets,
        _ => unreachable!("a memory category comes from the fixed catalogue"),
    }
}

fn snapshot() -> Option<YieldingMemoryRecord> {
    crate::vm_registries::with_current_or_fallback(|vm| vm.selected_memory_snapshot())
}

fn raise<'call>(call: &mut NativeCall<'call>, spec: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(spec)
        .expect("memory validation retains its exception terminal")
}

/// Return OTP's fixed, ordered nine-pair category list.
///
/// OTP source: erts/preloaded/src/erlang.erl memory/0 and aa_mem_data/1.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "memory",
    arity = 0,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_memory_0_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match snapshot() {
        Some(record) => {
            NativeOutcome::YieldingBifStart(YieldingBifStart::new(MemorySeed::All(record)))
        }
        None => raise(call, ExceptionSpec::ErrorName("notsup")),
    }
}

/// Return one category value or an ordered list with duplicates preserved.
///
/// OTP source: erts/preloaded/src/erlang.erl memory/1 and memory_1/2.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "memory",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_memory_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let list = match args.with_term_ref(0, |term| term.class()) {
        Ok(Ok(LexicalTermClass::Atom)) => false,
        Ok(Ok(LexicalTermClass::Nil | LexicalTermClass::ListCell)) => true,
        Ok(Ok(_)) => return raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => return raise(call, crate::arith::selected_projection_exception(error)),
        Err(error) => return raise(call, crate::arith::selected_access_exception(error)),
    };
    match snapshot() {
        Some(record) => NativeOutcome::YieldingBifStart(YieldingBifStart::new(if list {
            MemorySeed::List(record)
        } else {
            MemorySeed::Atom(record)
        })),
        None => raise(call, ExceptionSpec::ErrorName("notsup")),
    }
}

enum MemorySeed {
    All(YieldingMemoryRecord),
    Atom(YieldingMemoryRecord),
    List(YieldingMemoryRecord),
}

impl YieldingBifSeed for MemorySeed {
    fn root_seed_count(&self) -> usize {
        match self {
            Self::All(_) => 0,
            Self::Atom(_) => 1,
            Self::List(_) => 3,
        }
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match self {
            Self::All(_) => None,
            Self::Atom(_) => (index == 0).then_some(YieldingRootSeed::Argument(0)),
            Self::List(_) => [
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Nil,
                YieldingRootSeed::Nil,
            ]
            .get(index)
            .copied(),
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let continuation = match *self {
            Self::All(record) if roots.is_empty() => MemoryContinuation::All(record),
            Self::Atom(record) if roots.len() == 1 => MemoryContinuation::Atom(record, roots[0]),
            Self::List(record) if roots.len() == 3 => MemoryContinuation::List(MemoryList {
                record,
                cursor: roots[0],
                reversed: roots[1],
                result: roots[2],
                pending_head: None,
                categories: [0; CHUNK],
                category_len: 0,
                roots: [None; CHUNK],
                root_len: 0,
                phase: ListPhase::Walk,
            }),
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(continuation))
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the fixed-size list holder is already boxed as a yielding continuation; boxing it again adds a fallible allocation after root admission"
)]
enum MemoryContinuation {
    All(YieldingMemoryRecord),
    Atom(YieldingMemoryRecord, YieldingRootId),
    List(MemoryList),
}

fn reductions(work: usize) -> u32 {
    u32::try_from(work.div_ceil(32)).expect("one memory slice has bounded work")
}

impl MemoryContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self {
            Self::All(record) => {
                let record = *record;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let mut result = builder.nil()?;
                    for index in (0..CATEGORIES.len()).rev() {
                        let key = builder.atom(Atom::known(CATEGORIES[index]))?;
                        let bytes = builder.unsigned_integer(value(record, index))?;
                        let pair = builder.tuple(&[key, bytes])?;
                        result = builder.cons(pair, result)?;
                    }
                    builder.select_result(result)
                })
                .map_err(|_| YieldingResumeFailure::Build)?;
                context.return_prepared_term_plan(plan)?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            Self::Atom(record, root) => {
                let Some(atom) = context.atom_identity(*root)? else {
                    return Err(YieldingResumeFailure::BackendInvariant);
                };
                let Some(index) = category(atom.as_str()) else {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                };
                let bytes = value(*record, index);
                context.return_term(&[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let result = builder.unsigned_integer(bytes)?;
                    builder.select_result(result)
                })?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            Self::List(list) => list.resume_inner(context, work),
        }
    }
}

impl YieldingBifContinuation for MemoryContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        match self.resume_inner(context, &mut work) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => Ok(YieldingBifStep::Yielded {
                reductions: reductions(work),
            }),
            outcome => outcome,
        }
    }
}

#[derive(Clone, Copy)]
enum ListPhase {
    Walk,
    Reverse,
    Publish,
}

struct MemoryList {
    record: YieldingMemoryRecord,
    cursor: YieldingRootId,
    reversed: YieldingRootId,
    result: YieldingRootId,
    pending_head: Option<YieldingRootId>,
    categories: [u8; CHUNK],
    category_len: usize,
    roots: [Option<YieldingRootId>; CHUNK],
    root_len: usize,
    phase: ListPhase,
}

impl MemoryList {
    fn flush_categories(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let len = self.category_len;
        if len == 0 {
            return Ok(());
        }
        let categories = self.categories;
        let record = self.record;
        let target = self.reversed;
        context.replace_root(target, &[target], move |builder, roots| {
            let old = roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mut result = builder.existing(old)?;
            for index in categories.into_iter().take(len) {
                let index = usize::from(index);
                let key = builder.atom(Atom::known(CATEGORIES[index]))?;
                let bytes = builder.unsigned_integer(value(record, index))?;
                let pair = builder.tuple(&[key, bytes])?;
                result = builder.cons(pair, result)?;
            }
            builder.select_result(result)
        })?;
        self.category_len = 0;
        Ok(())
    }

    fn flush_roots(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let len = self.root_len;
        if len == 0 {
            return Ok(());
        }
        let mut roots = [self.result; CHUNK + 1];
        for (index, root) in self.roots[..len].iter().enumerate() {
            roots[index + 1] = root.ok_or(YieldingResumeFailure::InvalidRoot)?;
        }
        context.replace_root(self.result, &roots[..len + 1], move |builder, cohort| {
            let old = cohort
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mut result = builder.existing(old)?;
            for index in 1..=len {
                let pair = cohort
                    .get(index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let pair = builder.existing(pair)?;
                result = builder.cons(pair, result)?;
            }
            builder.select_result(result)
        })?;
        for root in &mut self.roots[..len] {
            context.release_root(root.take().ok_or(YieldingResumeFailure::InvalidRoot)?)?;
        }
        self.root_len = 0;
        Ok(())
    }

    fn accept_head(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let head = self
            .pending_head
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let index = context
            .atom_identity(head)?
            .as_ref()
            .and_then(|atom| category(atom.as_str()));
        let Some(index) = index else {
            context.raise_badarg()?;
            return Ok(Some(YieldingBifStep::Complete {
                reductions: reductions(work),
            }));
        };
        context.release_root(head)?;
        self.pending_head = None;
        self.categories[self.category_len] =
            u8::try_from(index).expect("the memory catalogue has fewer than 256 keys");
        self.category_len += 1;
        Ok(None)
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        while *work < CELLS_PER_SLICE {
            match self.phase {
                ListPhase::Walk => {
                    if self.category_len == CHUNK {
                        self.flush_categories(context)?;
                    }
                    *work += 1;
                    if self.pending_head.is_some() {
                        if let Some(done) = self.accept_head(context, *work)? {
                            return Ok(done);
                        }
                        continue;
                    }
                    match context.pop_list_root(self.cursor)? {
                        YieldingListCell::Cons { head } => {
                            self.pending_head = Some(head);
                            if let Some(done) = self.accept_head(context, *work)? {
                                return Ok(done);
                            }
                        }
                        YieldingListCell::Nil => {
                            self.flush_categories(context)?;
                            self.phase = ListPhase::Reverse;
                        }
                        YieldingListCell::Improper => {
                            context.raise_memory_function_clause(self.cursor, self.record)?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: reductions(*work),
                            });
                        }
                    }
                }
                ListPhase::Reverse => {
                    if self.root_len == CHUNK {
                        self.flush_roots(context)?;
                    }
                    *work += 1;
                    match context.pop_list_root(self.reversed)? {
                        YieldingListCell::Cons { head } => {
                            self.roots[self.root_len] = Some(head);
                            self.root_len += 1;
                        }
                        YieldingListCell::Nil => {
                            self.flush_roots(context)?;
                            self.phase = ListPhase::Publish;
                        }
                        YieldingListCell::Improper => {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                }
                ListPhase::Publish => {
                    context.return_root(self.result)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: reductions(*work),
                    });
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: reductions(*work),
        })
    }
}
