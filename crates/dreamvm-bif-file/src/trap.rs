//! Shared dirty-I/O trap helper for the `prim_file` BIFs.
//!
//! Two shapes, chosen by op cost:
//!
//! - **Long-blocking ops** (`open`, handle `write`, path metadata, mutation,
//!   directory, and link calls, cwd operations, file-info writes, `sync`,
//!   `datasync`, `advise`, `allocate`, `read_line`, and `pread`/`pwrite`)
//!   offload to a worker and park the process on a trap
//!   ([`trap_io_cancellable`]); freeing the scheduler thread pays for the park.
//!   Tokio supplies its blocking pool when present; a no-runtime scheduler
//!   drive uses the VM's bounded standard-worker fallback.
//! - **Cheap, high-frequency ops** (`read_pos`'s `seek`/`truncate`) run inline
//!   and do not park ([`run_io_inline`]). Parking these calls regressed DETS:
//!   thousands of small seeks paid the trap handoff cost and yielded in the
//!   middle of an operation, changing the on-disk layout from OTP. The inline
//!   behavior is therefore deliberate.
//!
//! ## What "cancellable" adds
//!
//! The unified helper threads a [`CancelToken`] through to the blocking closure
//! and installs a [`CancelOnDrop`] guard on the trap future. When the parked
//! process is killed the scheduler drops `pending_trap`, which drops the guard,
//! which flips the token, so a *checkpointing* closure bails promptly instead
//! of occupying a worker until natural completion (see
//! `dreamvm_resources::cancel` for the full lifecycle and the cooperative-only
//! limit). Most prim_file closures are single, uninterruptible syscalls and
//! therefore ignore the token. Checkpointable native work uses the same
//! cancellation primitive for longer closures. `read_line` checks between its
//! repeated syscalls, so cancellation releases its worker after the current
//! read returns.
//!
//! ## Exit interruption behavior
//!
//! A fatal or direct exit polls a pending trap once before interruption. A
//! completed operation keeps its real result; an operation that is still
//! pending is abandoned and resolves as `{error, closed}`. Linked exits remain
//! queued until the operation finishes, matching OTP ordering. The pending
//! fatal/direct case is an explicit prompt-shutdown deviation and is excluded
//! from the differential suites.

use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    FilenameWarning, PrimFileListDirReturnPlan, ResumeContext, ResumeDisposition, ResumeFailure,
    ResumeRecipe,
};
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
use dreamvm_resources::async_bif;
use dreamvm_resources::cancel::CancelToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::ResourceRef;
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, TermBuilder};
use erly_symbols::Atom;
use num_bigint::BigInt;

/// Process-independent semantic graph for one selected file reply.
///
/// Blocking workers return this host-owned description rather than building a
/// process-local `Term`. The selected resume recipe consumes it under the
/// exact destination's term builder.
#[derive(Clone, Debug)]
pub(crate) enum FileReply {
    Atom(Atom),
    Integer(BigInt),
    Binary(Vec<u8>),
    #[cfg(feature = "term-heap-kernel-migration")]
    Resource(ResourceRef),
    Tuple(Vec<Self>),
    List(Vec<Self>),
}

impl FileReply {
    pub(crate) fn atom(name: &str) -> Self {
        Self::Atom(Atom::from_utf8(name.as_bytes()).expect("file reply atom"))
    }

    pub(crate) fn integer(value: impl Into<BigInt>) -> Self {
        Self::Integer(value.into())
    }

    pub(crate) fn binary(bytes: Vec<u8>) -> Self {
        Self::Binary(bytes)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resource(resource: ResourceRef) -> Self {
        Self::Resource(resource)
    }

    pub(crate) fn tuple(fields: impl IntoIterator<Item = Self>) -> Self {
        Self::Tuple(fields.into_iter().collect())
    }

    pub(crate) fn list(items: impl IntoIterator<Item = Self>) -> Self {
        Self::List(items.into_iter().collect())
    }

    pub(crate) fn ok() -> Self {
        Self::atom("ok")
    }

    pub(crate) fn ok_value(value: Self) -> Self {
        Self::tuple([Self::ok(), value])
    }

    pub(crate) fn error(reason: Atom) -> Self {
        Self::tuple([Self::atom("error"), Self::Atom(reason)])
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn error_named(reason: &str) -> Self {
        Self::tuple([Self::atom("error"), Self::atom(reason)])
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn charlist(bytes: &[u8]) -> Self {
        let codepoints: Vec<Self> = match std::str::from_utf8(bytes) {
            Ok(value) => value
                .chars()
                .map(|value| Self::integer(i64::from(value as u32)))
                .collect(),
            Err(_) => bytes
                .iter()
                .map(|value| Self::integer(i64::from(*value)))
                .collect(),
        };
        Self::List(codepoints)
    }

    pub(crate) fn into_term(self) -> Term {
        match self {
            Self::Atom(atom) => Term::atom(atom),
            Self::Integer(value) => Term::from(value),
            Self::Binary(bytes) => Term::binary(bytes),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Resource(resource) => Term::resource(resource),
            Self::Tuple(fields) => Term::tuple(fields.into_iter().map(Self::into_term).collect()),
            Self::List(items) => items
                .into_iter()
                .rev()
                .fold(Term::nil(), |tail, item| Term::cons(item.into_term(), tail)),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Atom(atom) => builder.atom(atom),
            Self::Integer(value) => builder.bigint(value),
            Self::Binary(bytes) => builder.binary(OwnedBinaryBytes::from_vec(bytes)),
            Self::Resource(resource) => builder.resource(resource),
            Self::Tuple(fields) => {
                let mut built = Vec::new();
                built
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for field in fields {
                    built.push(field.build(builder)?);
                }
                builder.tuple(&built)
            }
            Self::List(items) => {
                let mut tail = builder.nil()?;
                for item in items.into_iter().rev() {
                    let head = item.build(builder)?;
                    tail = builder.cons(head, tail)?;
                }
                Ok(tail)
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum FileTrapTerminal {
    Return(FileReply),
    LoaderFileError {
        reply: FileReply,
        error: dreamvm_error::LoaderFileError,
    },
    PrimFileListDir {
        reply: FileReply,
        warnings: Vec<FilenameWarning>,
    },
    RaiseFunctionClause,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct FileResumeRecipe {
    terminal: FileTrapTerminal,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct FileListDirReturnPlan {
    reply: FileReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct FileLoaderReturnPlan {
    reply: FileReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::LoaderFileReturnPlan for FileLoaderReturnPlan {
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        let reply = self.reply.clone();
        dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = reply.build(builder)?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimFileListDirReturnPlan for FileListDirReturnPlan {
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        let reply = self.reply.clone();
        dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = reply.build(builder)?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn closed_reply() -> FileReply {
    FileReply::error_named("closed")
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for FileResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.terminal {
            FileTrapTerminal::Return(reply) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let result = reply.build(builder)?;
                builder.select_result(result)
            }),
            FileTrapTerminal::LoaderFileError { reply, error } => {
                context.return_loader_file_error(error, Box::new(FileLoaderReturnPlan { reply }))
            }
            FileTrapTerminal::PrimFileListDir { reply, warnings } => context
                .return_prim_file_list_dir(warnings, Box::new(FileListDirReturnPlan { reply })),
            FileTrapTerminal::RaiseFunctionClause => {
                context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(Atom::known("function_clause"))?;
                    builder.select_result(reason)
                })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn file_resume_recipe(terminal: FileTrapTerminal) -> Box<dyn ResumeRecipe + Send> {
    Box::new(FileResumeRecipe { terminal })
}

/// Offload a blocking prim_file op to a worker behind a cancellable trap.
///
/// `op` is the synchronous blocking work; it receives a [`CancelToken`] it may
/// poll at checkpoints to bail early on cancellation. Most prim_file closures
/// are single syscalls and ignore it.
///
/// - **Under a scheduler slot**: the process parks on
///   [`NativeOutcome::Trap`]. Tokio-backed drives use `spawn_blocking` for both
///   runtime flavors; a drive without Tokio uses a bounded standard-worker
///   pool. The trap future owns a [`CancelOnDrop`] guard, so dropping it
///   (process kill / exit-signal interrupt) cancels the token. A saturated or
///   unavailable fallback raises `error:system_limit`.
/// - **Outside a scheduler slot** (focused unit tests and native re-entry): the
///   op runs synchronously on the current thread with a never-cancelled token
///   and returns directly via [`NativeOutcome::Return`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trap_io_cancellable<F>(op: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce(CancelToken) -> Term + Send + 'static,
{
    // The blocking worker may build the result term, but the shared trap slot
    // only carries certified detached owners. Unwrap after the scheduler takes
    // the slot at resume.
    trap_io_cancellable_build(
        move |token| OffHeapTerm::detach(&op(token)),
        OffHeapTerm::into_term,
    )
}

/// Selected cancellable file trap for a complete semantic reply graph.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn trap_io_cancellable<F>(op: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce(CancelToken) -> FileReply + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_resume_with(
        op,
        |reply| Ok(reply.into_term()),
        |reply| file_resume_recipe(FileTrapTerminal::Return(reply)),
        || file_resume_recipe(FileTrapTerminal::Return(closed_reply())),
    )
}

/// A cancellable dirty-I/O trap that separates the blocking operation from
/// result-term construction.
///
/// `op` runs the blocking I/O on the pool and yields plain data `T`; `build`
/// maps it into the `{ok, _}` / `{error, _}` term at resume, in-slot (via
/// [`dreamvm_resources::native_trap::trap_blocking_with`], which polls
/// with the resuming process's young `Region` installed). So a list spine,
/// `prim_file:pread/2`'s `{ok, [Bin]}`, conses on the resuming process's
/// GC-reclaimable heap instead of the off-slot immortal `Box`-RAII form a
/// worker-thread build strands. Single-result ops ([`trap_io_cancellable`])
/// pass the identity build; only their term-build site moves.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trap_io_cancellable_build<F, T, B>(
    op: F,
    build: B,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_with(
        op,
        move |data| Ok(build(data)),
        file_closed_dead,
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn trap_io_cancellable_try_build<F, T, B>(
    op: F,
    build: B,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
    B: FnOnce(T) -> Result<Term, Exception> + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_with(op, build, file_closed_dead)
}

/// Selected cancellable trap with a host result and semantic reply builder.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn trap_io_cancellable_build<F, T, B>(
    op: F,
    build: B,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
    B: Fn(T) -> FileReply + Clone + Send + 'static,
{
    let off_slot = build.clone();
    dreamvm_resources::native_trap::trap_blocking_resume_with(
        op,
        move |data| Ok(off_slot(data).into_term()),
        move |data| file_resume_recipe(FileTrapTerminal::Return(build(data))),
        || file_resume_recipe(FileTrapTerminal::Return(closed_reply())),
    )
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn test_pid() -> dreamvm_term::Pid {
        dreamvm_term::Pid::external(erly_symbols::Pid::new(
            Atom::from_utf8(b"nonode@nohost").expect("node atom"),
            1,
            0,
            0,
        ))
    }

    async fn await_completion(outcome: NativeOutcome) -> dreamvm_error::TrapCompletion {
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("attributed file work must trap")
        };
        tokio::time::timeout(Duration::from_secs(2), trap)
            .await
            .expect("file trap completion deadline")
    }

    #[test]
    fn selected_off_slot_reply_preserves_nested_shape() {
        let outcome = trap_io_cancellable(|_token| {
            FileReply::ok_value(FileReply::tuple([
                FileReply::binary(b"data".to_vec()),
                FileReply::integer(u64::MAX),
            ]))
        })
        .expect("off-slot selected file reply");
        let NativeOutcome::Return(term) = outcome else {
            panic!("off-slot selected file work must return synchronously")
        };
        let dreamvm_term::ReprView::Tuple(outer) = term.view() else {
            panic!("expected ok tuple")
        };
        assert_eq!(outer.len(), 2);
        assert_eq!(
            outer[0].as_atom().map(|atom| atom.atom().as_str()),
            Some("ok")
        );
        let dreamvm_term::ReprView::Tuple(value) = outer[1].view() else {
            panic!("expected nested reply tuple")
        };
        assert_eq!(value[0].as_binary(), Some(&b"data"[..]));
        assert_eq!(
            value[1]
                .as_bigint()
                .and_then(num_traits::ToPrimitive::to_u64),
            Some(u64::MAX)
        );
    }

    #[test]
    fn selected_dead_reply_preserves_closed_shape() {
        let term = closed_reply().into_term();
        let dreamvm_term::ReprView::Tuple(fields) = term.view() else {
            panic!("expected error tuple")
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields[0].as_atom().map(|atom| atom.atom().as_str()),
            Some("error")
        );
        assert_eq!(
            fields[1].as_atom().map(|atom| atom.atom().as_str()),
            Some("closed")
        );
    }

    #[test]
    fn selected_list_dir_return_source_reseals_a_rootless_plan_per_attempt() {
        let source = FileListDirReturnPlan {
            reply: FileReply::ok_value(FileReply::list([
                FileReply::charlist(b"first"),
                FileReply::charlist(b"second"),
            ])),
        };

        let first = source
            .prepare_plan()
            .expect("first destination attempt seals a plan");
        drop(first);
        let retry = source
            .prepare_plan()
            .expect("retry seals a fresh plan from the same host reply");
        drop(retry);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_worker_result_carries_only_a_resume_recipe() {
        dreamvm_resources::async_bif::set_current_pid(test_pid());
        let outcome =
            trap_io_cancellable(|_token| FileReply::ok()).expect("attributed selected file work");
        dreamvm_resources::async_bif::clear_current_pid();
        assert!(matches!(
            await_completion(outcome).await,
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_worker_death_uses_the_closed_resume_recipe() {
        dreamvm_resources::async_bif::set_current_pid(test_pid());
        let outcome = trap_io_cancellable(|_token| -> FileReply {
            panic!("injected selected file worker panic")
        })
        .expect("attributed selected file work");
        dreamvm_resources::async_bif::clear_current_pid();
        assert!(matches!(
            await_completion(outcome).await,
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_selected_trap_cancels_checkpointing_worker() {
        let entered = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_entered = Arc::clone(&entered);
        let worker_cancelled = Arc::clone(&cancelled);
        dreamvm_resources::async_bif::set_current_pid(test_pid());
        let outcome = trap_io_cancellable(move |token| {
            worker_entered.store(true, Ordering::SeqCst);
            while !token.is_cancelled() {
                std::thread::yield_now();
            }
            worker_cancelled.store(true, Ordering::SeqCst);
            FileReply::ok()
        })
        .expect("attributed selected file work");
        dreamvm_resources::async_bif::clear_current_pid();
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("attributed file work must trap")
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(entered.load(Ordering::SeqCst));
        drop(trap);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cancelled.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(cancelled.load(Ordering::SeqCst));
    }
}

/// Selected destination-scoped dirty-I/O trap boundary.
///
/// The synchronous builder remains off-slot only. Attributed future state
/// carries plain worker data and a recipe constructor, never `Term` or an
/// exception rooted in a process arena.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn trap_io_cancellable_resume_with<F, T, OffSlot, Build, Dead>(
    op: F,
    off_slot: OffSlot,
    build: Build,
    dead: Dead,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
    OffSlot: FnOnce(T) -> Result<Term, Exception>,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_resume_with(op, off_slot, build, dead)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn file_closed_dead() -> Result<Term, Exception> {
    let atom = |name: &[u8]| {
        Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom is valid UTF-8"))
    };
    Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
}

/// Whether we are running under a multi-thread Tokio runtime.
///
/// Used only by [`run_io_inline`] to choose `block_in_place` (valid only on a
/// multi-thread runtime) versus a direct synchronous call.
fn on_multi_thread_runtime() -> bool {
    tokio::runtime::Handle::try_current()
        .map(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        .unwrap_or(false)
}

/// Run a cheap, high-frequency blocking operation inline without parking the
/// BEAM process on a trap.
///
/// This is the correct shape for `read_pos`'s `seek`/`truncate` (and any op that
/// fires thousands of times in a tight loop, e.g. DETS random access): parking
/// each one on a `spawn_blocking` trap would pay the per-operation handoff and
/// yield the process mid-operation, allowing file writes to interleave
/// differently from OTP. Longer operations such as `fsync`, `copy`,
/// `sendfile`, `fadvise`, and `fallocate` keep using
/// [`trap_io_cancellable`].
///
/// On a multi-thread runtime the op runs under `block_in_place` so a slow disk
/// syscall does not starve the tokio event loop; off it (`Vm::run_scheduled`'s
/// current-thread drive, or no runtime, where `block_in_place` would panic)
/// it runs directly. Either way the result returns via [`NativeOutcome::Return`]
/// with no trap and no yield.
pub(crate) fn run_io_inline<F>(op: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce() -> Term,
{
    let result = if on_multi_thread_runtime() {
        tokio::task::block_in_place(op)
    } else {
        op()
    };
    Ok(NativeOutcome::Return(result))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use erly_symbols::Atom;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    fn test_pid() -> dreamvm_term::Pid {
        let node = Atom::from_utf8(b"nonode@nohost").expect("atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn ok_term() -> Term {
        Term::atom(Atom::from_utf8(b"ok").expect("atom"))
    }

    type Trap = Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>;

    fn poll_without_async_driver(mut trap: Trap) -> Result<Term, Exception> {
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match trap.as_mut().poll(&mut context) {
                Poll::Ready(result) => return result,
                Poll::Pending if Instant::now() < deadline => std::thread::yield_now(),
                Poll::Pending => panic!("blocking trap did not complete"),
            }
        }
    }

    fn prove_attributed_blocking_work_traps(current_thread_runtime: bool) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (returned_tx, returned_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let accounting = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        let caller_accounting = Arc::clone(&accounting);

        let caller = std::thread::spawn(move || {
            async_bif::set_current_pid(test_pid());
            dreamvm_resources::blocking_pool::set_current(caller_accounting);
            let runtime = current_thread_runtime.then(|| {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("build current-thread runtime")
            });
            let op = move |_token| {
                entered_tx.send(()).expect("report worker entry");
                release_rx.recv().expect("release blocking worker");
                ok_term()
            };
            let outcome = match runtime.as_ref() {
                Some(runtime) => {
                    // This is the embedded shape: a current-thread runtime is
                    // entered on the scheduler's ordinary OS thread.
                    let _entered = runtime.enter();
                    trap_io_cancellable(op)
                }
                None => trap_io_cancellable(op),
            }
            .expect("attributed blocking op is accepted");
            returned_tx.send(()).expect("report helper return");

            let result = match outcome {
                NativeOutcome::Trap(trap) => poll_without_async_driver(trap)
                    .map_err(|error| format!("blocking trap raised: {error:?}"))
                    .map(|term| term == ok_term()),
                other => Err(format!("attributed blocking op returned inline: {other:?}")),
            };

            dreamvm_resources::blocking_pool::clear_current();
            async_bif::clear_current_pid();
            result_tx.send(result).expect("report trap result");
        });

        let returned_before_release = returned_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let body_started = entered_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let tracked_while_blocked = accounting.in_flight() == 1;
        release_tx.send(()).expect("release blocking worker");
        let result = result_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocking trap completes after release");
        caller.join().expect("blocking trap caller exits");

        assert!(
            returned_before_release,
            "blocking file helper occupied its attributed scheduler slot"
        );
        assert!(body_started, "blocking file worker did not start");
        assert!(
            tracked_while_blocked,
            "blocking file worker bypassed per-VM accounting"
        );
        assert!(result.expect("blocking trap succeeds"));
        assert_eq!(accounting.in_flight(), 0);
    }

    /// Many processes each parked on a dirty, *checkpointing* closure are killed
    /// at once (their trap futures are dropped, exactly as the scheduler drops
    /// `pending_trap`). Every closure must observe cancellation and bail rather
    /// than occupy a blocking-pool thread until natural completion, and the pool
    /// must drain promptly afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn kill_storm_checkpointing_closures_bail_promptly() {
        // Force the trap path: `owning_pid_attribution()` is `Some` under a
        // scheduler slot. The loop below has no `.await`, so we stay on this
        // worker thread and the attribution read sees this stamp.
        async_bif::set_current_pid(test_pid());

        const N: usize = 8;
        // A natural deadline long enough that a NON-cancelling closure is still
        // spinning when we assert -- so "bailed" is distinguishable from
        // "finished on its own".
        const NATURAL_DEADLINE: u64 = 20_000_000_000;

        let bailed = Arc::new(AtomicUsize::new(0));
        let completed_naturally = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(AtomicUsize::new(0));

        let mut traps = Vec::with_capacity(N);
        for _ in 0..N {
            let bailed = bailed.clone();
            let completed_naturally = completed_naturally.clone();
            let exited = exited.clone();
            let entered = entered.clone();
            let outcome = trap_io_cancellable(move |token| {
                entered.fetch_add(1, Ordering::Relaxed);
                let mut i: u64 = 0;
                while i < NATURAL_DEADLINE {
                    if token.is_cancelled() {
                        bailed.fetch_add(1, Ordering::Relaxed);
                        exited.fetch_add(1, Ordering::Relaxed);
                        return ok_term();
                    }
                    i += 1;
                    std::hint::spin_loop();
                }
                completed_naturally.fetch_add(1, Ordering::Relaxed);
                exited.fetch_add(1, Ordering::Relaxed);
                ok_term()
            })
            .expect("under a scheduler slot the op traps");
            match outcome {
                NativeOutcome::Trap(future) => traps.push(future),
                other => panic!("expected Trap under attribution, got {other:?}"),
            }
        }

        // Only closure bodies can update the outcome counters below. Wait for
        // every body to start so a queued operation that is cancelled before
        // entry is not mistaken for a cancellation failure.
        let start = Instant::now();
        while entered.load(Ordering::Relaxed) < N && start.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            entered.load(Ordering::Relaxed),
            N,
            "all checkpointing closures must enter before the kill storm"
        );

        // The kill storm: drop every trap future at once. Each drop fires its
        // `CancelOnDrop`, flipping that closure's token.
        drop(traps);

        // Every checkpointing closure must exit promptly by observing the flag.
        let start = Instant::now();
        while exited.load(Ordering::Relaxed) < N && start.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(
            exited.load(Ordering::Relaxed),
            N,
            "all closures must exit after the kill storm (still-spinning = cancel ignored)"
        );
        assert_eq!(
            completed_naturally.load(Ordering::Relaxed),
            0,
            "no closure may run to natural completion -- they must bail on cancellation"
        );
        assert_eq!(
            bailed.load(Ordering::Relaxed),
            N,
            "every closure must observe cancellation and bail early"
        );

        // Prompt-drain proof: the blocking pool is free again, so a fresh
        // offload runs without queueing behind cancelled closures.
        let drain_start = Instant::now();
        tokio::task::spawn_blocking(|| ())
            .await
            .expect("blocking pool healthy");
        assert!(
            drain_start.elapsed() < Duration::from_secs(1),
            "blocking pool must drain promptly after the kill storm"
        );
    }

    #[test]
    fn attributed_current_thread_runtime_returns_before_blocking_body() {
        prove_attributed_blocking_work_traps(true);
    }

    #[test]
    fn attributed_no_runtime_returns_before_blocking_body() {
        prove_attributed_blocking_work_traps(false);
    }

    #[test]
    fn no_runtime_burst_has_a_bounded_worker_population() {
        const OPERATIONS: usize = 32;
        const EXPECTED_MAX_WORKERS: usize = 4;

        let accounting = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        let release = Arc::new(AtomicBool::new(false));
        async_bif::set_current_pid(test_pid());
        dreamvm_resources::blocking_pool::set_current(Arc::clone(&accounting));

        let mut traps = Vec::with_capacity(OPERATIONS);
        for _ in 0..OPERATIONS {
            let release = Arc::clone(&release);
            let outcome = trap_io_cancellable(move |token| {
                while !release.load(Ordering::Acquire) && !token.is_cancelled() {
                    std::thread::yield_now();
                }
                ok_term()
            })
            .expect("fallback queue accepts the bounded burst");
            match outcome {
                NativeOutcome::Trap(trap) => traps.push(trap),
                other => panic!("expected no-runtime Trap, got {other:?}"),
            }
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while accounting.in_flight() < EXPECTED_MAX_WORKERS && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let observed = accounting.in_flight();
        release.store(true, Ordering::Release);
        for trap in traps {
            poll_without_async_driver(trap).expect("burst trap completes");
        }
        dreamvm_resources::blocking_pool::clear_current();
        async_bif::clear_current_pid();

        assert_eq!(
            observed, EXPECTED_MAX_WORKERS,
            "a no-runtime burst must reuse a bounded worker population"
        );
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn no_runtime_queue_saturation_raises_system_limit() {
        const EXPECTED_WORKERS: usize = 4;
        const EXPECTED_QUEUE_CAPACITY: usize = 64;

        let accounting = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_unknown_pool_size(),
        );
        async_bif::set_current_pid(test_pid());
        dreamvm_resources::blocking_pool::set_current(Arc::clone(&accounting));

        let mut traps = Vec::with_capacity(EXPECTED_WORKERS + EXPECTED_QUEUE_CAPACITY);
        for _ in 0..EXPECTED_WORKERS {
            let outcome = trap_io_cancellable(move |token| {
                while !token.is_cancelled() {
                    std::thread::yield_now();
                }
                ok_term()
            })
            .expect("worker-running job admitted");
            let NativeOutcome::Trap(trap) = outcome else {
                panic!("expected no-runtime trap");
            };
            traps.push(trap);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while accounting.in_flight() < EXPECTED_WORKERS && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(accounting.in_flight(), EXPECTED_WORKERS);

        for _ in 0..EXPECTED_QUEUE_CAPACITY {
            let outcome =
                trap_io_cancellable(move |_token| ok_term()).expect("bounded queue slot admitted");
            let NativeOutcome::Trap(trap) = outcome else {
                panic!("expected queued no-runtime trap");
            };
            traps.push(trap);
        }
        let error = trap_io_cancellable(move |_token| ok_term())
            .expect_err("one operation beyond the queue bound must be rejected");
        assert_eq!(
            error.value.as_atom().map(|atom| atom.atom().as_str()),
            Some("system_limit")
        );

        drop(traps);
        dreamvm_resources::blocking_pool::clear_current();
        async_bif::clear_current_pid();
        let deadline = Instant::now() + Duration::from_secs(2);
        while accounting.in_flight() != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn dropping_no_runtime_trap_cancels_fallback_worker() {
        let entered = Arc::new(AtomicBool::new(false));
        let observed = Arc::new(AtomicBool::new(false));
        let worker_entered = Arc::clone(&entered);
        let worker_observed = Arc::clone(&observed);
        async_bif::set_current_pid(test_pid());
        let outcome = trap_io_cancellable(move |token| {
            worker_entered.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if token.is_cancelled() {
                    worker_observed.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::yield_now();
            }
            ok_term()
        })
        .expect("no-runtime attributed op traps");
        async_bif::clear_current_pid();
        let trap = match outcome {
            NativeOutcome::Trap(trap) => trap,
            other => panic!("expected no-runtime Trap, got {other:?}"),
        };

        let deadline = Instant::now() + Duration::from_secs(1);
        while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            entered.load(Ordering::SeqCst),
            "fallback worker did not start"
        );
        drop(trap);

        let deadline = Instant::now() + Duration::from_secs(1);
        while !observed.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            observed.load(Ordering::SeqCst),
            "dropping the trap did not cancel its fallback worker"
        );
    }

    #[test]
    fn no_runtime_worker_panic_keeps_closed_error_shape() {
        async_bif::set_current_pid(test_pid());
        let outcome =
            trap_io_cancellable(move |_token| -> Term { panic!("injected file worker panic") })
                .expect("no-runtime attributed op traps");
        async_bif::clear_current_pid();
        let trap = match outcome {
            NativeOutcome::Trap(trap) => trap,
            other => panic!("expected no-runtime Trap, got {other:?}"),
        };
        let term = poll_without_async_driver(trap).expect("worker panic returns closed value");
        let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
            panic!("expected {{error, closed}}, got {term:?}");
        };
        assert_eq!(elements.len(), 2);
        let dreamvm_term::ReprView::Atom(kind) = elements[0].view() else {
            panic!("expected error atom, got {:?}", elements[0]);
        };
        let dreamvm_term::ReprView::Atom(reason) = elements[1].view() else {
            panic!("expected closed atom, got {:?}", elements[1]);
        };
        assert_eq!(kind.atom().as_str(), "error");
        assert_eq!(reason.atom().as_str(), "closed");
    }

    /// A completing cancellable file trap must poke the socket-delivery waker
    /// so an idle scheduler resumes it within one loop trip instead of waiting
    /// out the `park_for_io(10)` backstop.
    ///
    /// The socket trap path fires `socket_delivery::waker()` on completion. A
    /// file trap that does not fire it can wait for the scheduler's bounded
    /// 10 ms park interval before `resume_completed_traps` polls again. The
    /// shared slot-and-wake helper avoids that latency.
    ///
    /// The trap arms on this test thread, so `socket_delivery::waker()` shares
    /// this thread's fallback registry's callback list -- registering the
    /// observer on `current_or_fallback()` here sees the completion poke.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellable_trap_completion_pokes_delivery_waker() {
        use std::sync::atomic::AtomicBool;

        let fired = Arc::new(AtomicBool::new(false));
        let observer = Arc::clone(&fired);
        dreamvm_resources::socket_delivery::current_or_fallback()
            .register_waker(Arc::new(move || observer.store(true, Ordering::SeqCst)));

        let blocking_pool = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(4),
        );
        dreamvm_resources::blocking_pool::set_current(Arc::clone(&blocking_pool));
        let observed_pool = Arc::clone(&blocking_pool);

        async_bif::set_current_pid(test_pid());
        let outcome = trap_io_cancellable(move |_token| {
            assert!(
                observed_pool.in_flight() >= 1,
                "the blocking closure must be counted while it owns a pool thread"
            );
            std::thread::sleep(Duration::from_millis(50));
            ok_term()
        })
        .expect("under a multi-thread runtime + slot the op traps");
        let _fut = match outcome {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap under attribution, got {other:?}"),
        };

        // The blocking op completes on the pool thread and must poke the waker
        // there (independent of anyone polling the trap future). Bounded wait.
        let start = Instant::now();
        while !fired.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            fired.load(Ordering::SeqCst),
            "a completing file trap must poke the socket-delivery waker so a \
             parked scheduler resumes it promptly"
        );

        async_bif::clear_current_pid();
        dreamvm_resources::blocking_pool::clear_current();
    }

    /// Off a scheduler slot (`owning_pid_attribution()` is `None`) the op runs
    /// synchronously and returns its value directly -- no runtime, no trap.
    #[test]
    fn off_scheduler_runs_synchronously() {
        // No `set_current_pid`: attribution is None on a fresh thread.
        let observed_token = Arc::new(AtomicUsize::new(0));
        let seen = observed_token.clone();
        let outcome = trap_io_cancellable(move |token| {
            // The synchronous path hands a never-cancelled token.
            if !token.is_cancelled() {
                seen.fetch_add(1, Ordering::Relaxed);
            }
            ok_term()
        })
        .expect("sync path never errors");
        match outcome {
            NativeOutcome::Return(t) => assert_eq!(t, ok_term()),
            other => panic!("expected synchronous Return off-slot, got {other:?}"),
        }
        assert_eq!(observed_token.load(Ordering::Relaxed), 1);
    }
}
