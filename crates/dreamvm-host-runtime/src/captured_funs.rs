//! First-class Captured Rust Funs (`HDR_CLOSURE` `CLOSURE_FLAG_NATIVE_FUN = 1 << 3`,
//! `ColdKind::NativeCallable`, `0` `.beam` wrapper modules, `0..=255` arity).
//!
//! Provides five explicit closure constructors with honest Rust bounds:
//! 1. [`Node::fun`] / [`AsyncCtx::fun`] / [`ServiceContext::fun`]: `Fn + Send + Sync + 'static`
//! 2. [`Node::fun_async`]: same-pid async cross-language activation preserving caller
//!    `Pid`, process dictionary, and Cranelift JIT eligibility on child `.beam` calls
//! 3. [`Node::fun_mut`]: `FnMut + Send + 'static` (`!Sync` state safe; short custody take without
//!    holding a `Mutex` across user code, `error:callback_busy` when called while its body
//!    runs, `error:callback_poisoned` on panic)
//! 4. [`Node::fun_once`]: `FnOnce + Send + 'static` (arity and argument decode checked *before*
//!    claiming the body; `error:callback_consumed` thereafter)
//! 5. [`Node::with_callback_scope`]: borrowed `'scope` captures with zero `unsafe`, fencing
//!    admission and draining active borrows before scope exit (`error:callback_closed` thereafter)

use core::fmt;
use core::future::Future;
use core::marker::PhantomData;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use dreamvm_core_actor::{
    AsyncFunOutcome, BoxedAsyncFunFactory, DetachedTerm, rust_panic_exit_reason,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdRef, NativeCallableObj, NativeCallableResult, SharedColdResourceTable,
    read_cold_handle,
};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_EXIT, ATOM_THROW, AtomTable, BrandWord, CLOSURE_FLAG_NATIVE_FUN,
    HDR_CLOSURE, HDR_SUBTAG_MASK, NATIVE_FUN_MODULE_NAME, RawWord, TAG_BOXED,
};
use dreamvm_nif::ExceptionClass;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnByteScratch,
    TurnDecoder, encode_to_detached_slab_with_node,
};
use erly_symbols::{Atom, Pid};

use crate::core_host::{CoreAsyncCtx, CoreNodeInner, ProcessDest};
use crate::sdk::{AsyncCtx, CallError, EvalError, Node, SendError, ServiceContext};

static NEXT_NATIVE_FUN_UNIQ: AtomicU64 = AtomicU64::new(1);

fn alloc_uniq128(table_id: usize) -> u128 {
    let seq = NEXT_NATIVE_FUN_UNIQ.fetch_add(1, Ordering::Relaxed);
    ((table_id as u128) << 64) | u128::from(seq)
}

/// Errors returned when constructing or invoking a Captured Rust Fun.
#[derive(Debug, thiserror::Error)]
pub enum CallbackError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Requested arity exceeds BEAM's `0..=255` function arity bound.
    #[error("arity {0} exceeds BEAM's 255-argument limit")]
    ArityOutOfRange(usize),
    /// The argument type fixes no arity at compile time (`Vec<OwnedTerm>` or a
    /// custom [`FunArgs`] with `STATIC_ARITY = None`). Use a fixed-arity tuple
    /// argument type such as `(A,)` or `(A, B)`; a shared `'static` closure
    /// that takes `Vec<OwnedTerm>` can name its arity with [`Node::fun_arity`].
    #[error(
        "argument type has no static arity; use a fixed-arity tuple such as (A,) or (A, B), \
         or Node::fun_arity for a shared 'static closure over Vec<OwnedTerm>"
    )]
    ArityNotStatic,
    /// Rejects incoming arguments as `error:badarg`.
    #[error("badarg")]
    BadArg,
    /// Raises an explicit BEAM exception `(class, reason)` at the call site.
    #[error("raised {}:{}", class.as_str(), reason.display_limited(1024))]
    Raise {
        /// BEAM exception class (`error`, `exit`, `throw`).
        class: ExceptionClass,
        /// Detached BEAM reason term.
        reason: OwnedTerm,
    },
    /// Raises `error:{host_error, OpAtom, DetailBin}` from a Rust host I/O failure.
    #[error("host error in {op}: {detail}")]
    Host {
        /// Short operation tag. Interned as an atom when the error is raised
        /// into the VM; OTP's 255-character atom limit makes a longer tag fall
        /// back to `host` there, while the Rust display string always keeps
        /// the original tag.
        op: &'static str,
        /// Human-readable error detail.
        detail: String,
    },
    /// Propagates a child `EvalError` (re-raising caught BEAM exceptions directly).
    #[error(transparent)]
    Eval(#[from] EvalError),
}

use dreamvm_nif::OwnedTerm;

impl dreamvm_nif::typed_bif::TypedBifRaiseError for CallbackError {
    #[inline]
    fn into_bif_err(self) -> dreamvm_core_bif::BifErr {
        match self {
            Self::VmStopped => dreamvm_core_bif::BifErr::SystemLimit,
            Self::ArityOutOfRange(_) | Self::ArityNotStatic | Self::BadArg => {
                dreamvm_core_bif::BifErr::BadArg
            }
            Self::Raise { .. } | Self::Host { .. } | Self::Eval(_) => {
                dreamvm_core_bif::BifErr::BadArg
            }
        }
    }
}

impl CallbackError {
    /// Constructs a host error (`error:{host_error, Op, Detail}`).
    #[must_use]
    pub fn host(op: &'static str, detail: impl Into<String>) -> Self {
        Self::Host {
            op,
            detail: detail.into(),
        }
    }

    /// Raises `error:Reason` with any encodable term. A reason that fails to
    /// encode becomes the `encode_error` atom instead, so the raise still
    /// carries an exception the BEAM side can see.
    pub fn error_term<T: BeamEncode>(node: &Node, reason: T) -> Self {
        let reason_term = node
            .encode_term(&reason)
            .unwrap_or_else(|_| OwnedTerm::from_atom(Atom::known("encode_error")));
        Self::Raise {
            class: ExceptionClass::Error,
            reason: reason_term,
        }
    }

    fn into_callable_result(
        self,
        heap: &mut RegionOwner,
        inner: &CoreNodeInner,
    ) -> NativeCallableResult {
        fn raise<T: BeamEncode>(
            inner: &CoreNodeInner,
            heap: &mut RegionOwner,
            class_atom: u32,
            reason: &T,
        ) -> NativeCallableResult {
            raised_or_system_limit(class_atom, inner.encode_on(reason, heap), &inner.atoms)
        }
        match self {
            Self::VmStopped => NativeCallableResult::Closed,
            Self::ArityOutOfRange(_) | Self::ArityNotStatic | Self::BadArg => {
                NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason: RawWord::atom(ATOM_BADARG),
                }
            }
            Self::Raise { class, reason } => raise(inner, heap, class_atom_of(class), &reason),
            Self::Host { op, detail } => {
                let tup = (
                    Atom::from_utf8(b"host_error").expect("atom"),
                    Atom::from_utf8(op.as_bytes()).unwrap_or_else(|_| Atom::known("host")),
                    dreamvm_nif::Bytes::from(detail.into_bytes()),
                );
                raise(inner, heap, ATOM_ERROR, &tup)
            }
            Self::Eval(EvalError::Raised { class, reason, .. }) => {
                raise(inner, heap, class_atom_of(class), &reason)
            }
            Self::Eval(other) => {
                let msg = dreamvm_nif::Bytes::from(other.to_string().into_bytes());
                raise(inner, heap, ATOM_ERROR, &(Atom::known("eval_error"), msg))
            }
        }
    }

    fn into_async_outcome(self, inner: &CoreNodeInner) -> AsyncFunOutcome {
        let mut temp = RegionOwner::with_capacity(64, 8);
        if let Self::Eval(EvalError::Raised {
            class,
            reason,
            stacktrace,
        }) = self
        {
            let Ok(reason_w) = inner.encode_on(&reason, &mut temp) else {
                return async_system_limit(&inner.atoms);
            };
            let reason_det = DetachedTerm::from_owner(&mut temp, reason_w);
            let trace_w = inner
                .encode_on(&stacktrace, &mut temp)
                .unwrap_or(RawWord::nil());
            let trace_det = DetachedTerm::from_owner(&mut temp, trace_w);
            return AsyncFunOutcome::Raised {
                class_atom: class_atom_of(class),
                reason: reason_det,
                stacktrace: Some(trace_det),
                error_info_module: None,
            };
        }
        // `into_callable_result` produces only `Raised` and `Closed`: a VM that
        // stopped between construction and invocation lands here.
        match self.into_callable_result(&mut temp, inner) {
            NativeCallableResult::Raised { class_atom, reason } => AsyncFunOutcome::Raised {
                class_atom,
                reason: DetachedTerm::from_owner(&mut temp, reason),
                stacktrace: None,
                error_info_module: None,
            },
            _ => AsyncFunOutcome::Raised {
                class_atom: ATOM_ERROR,
                reason: DetachedTerm::immediate(RawWord::atom(
                    inner.atoms.intern("callback_closed"),
                )),
                stacktrace: None,
                error_info_module: None,
            },
        }
    }
}

const fn class_atom_of(class: ExceptionClass) -> u32 {
    match class {
        ExceptionClass::Error => ATOM_ERROR,
        ExceptionClass::Exit => ATOM_EXIT,
        ExceptionClass::Throw => ATOM_THROW,
    }
}

/// The exception `class_atom:reason` once `reason` is encoded.
///
/// A reason that cannot be encoded is lost, so the callback raises
/// `error:system_limit`, the way every other encoding failure in a callback
/// surfaces. The requested class does not survive: a `throw` or `exit` whose
/// reason was replaced would hand a caller's `catch` a value nobody threw.
fn raised_or_system_limit(
    class_atom: u32,
    encoded: Result<RawWord, CoreEncodeError>,
    atoms: &AtomTable,
) -> NativeCallableResult {
    match encoded {
        Ok(reason) => NativeCallableResult::Raised { class_atom, reason },
        Err(_) => NativeCallableResult::Raised {
            class_atom: ATOM_ERROR,
            reason: RawWord::atom(atoms.intern("system_limit")),
        },
    }
}

/// `error:system_limit` for an async callback.
fn async_system_limit(atoms: &AtomTable) -> AsyncFunOutcome {
    AsyncFunOutcome::Raised {
        class_atom: ATOM_ERROR,
        reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("system_limit"))),
        stacktrace: None,
        error_info_module: None,
    }
}

/// Convenience alias for `Result<T, CallbackError>`.
pub type CallbackResult<T> = Result<T, CallbackError>;

/// Return conversion for Captured Rust Fun bodies (`T` or `Result<T, CallbackError>`).
pub trait IntoCallbackReturn<Out> {
    /// Converts the Rust return value into `Result<Out, CallbackError>`.
    ///
    /// # Errors
    ///
    /// Propagates any [`CallbackError`] returned by the callback body.
    fn into_callback_result(self) -> Result<Out, CallbackError>;
}

impl<T: BeamEncode> IntoCallbackReturn<T> for T {
    #[inline]
    fn into_callback_result(self) -> Result<T, CallbackError> {
        Ok(self)
    }
}

impl<T: BeamEncode> IntoCallbackReturn<T> for Result<T, CallbackError> {
    #[inline]
    fn into_callback_result(self) -> Result<T, CallbackError> {
        self
    }
}

impl<T: BeamEncode> IntoCallbackReturn<T> for Result<T, EvalError> {
    #[inline]
    fn into_callback_result(self) -> Result<T, CallbackError> {
        self.map_err(CallbackError::Eval)
    }
}

/// Argument tuple grammar decoded directly from a BEAM turn. The built-in
/// implementations are `()` through 8-tuples (each `STATIC_ARITY = Some(u8)`)
/// and dynamic `Vec<OwnedTerm>` (`STATIC_ARITY = None`, runtime arities
/// `0..=255`); foreign crates may add their own implementations, which choose
/// their `STATIC_ARITY` under the same contract.
pub trait FunArgs: Sized + Send + 'static {
    /// Compile-time arity (`Some(0..=8)`), or `None` for runtime-sized `Vec<OwnedTerm>`.
    const STATIC_ARITY: Option<u8>;

    /// Decodes `args` from `heap` without intermediate AST allocation.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] when any argument fails `BeamDecode`.
    fn decode_args(
        args: &[RawWord],
        heap: &RegionOwner,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
        nodes: &Arc<dreamvm_core_word::NodeIdentityTable>,
        local_node: &Atom,
        creation: u32,
    ) -> Result<Self, CoreDecodeError>;
}

impl FunArgs for () {
    const STATIC_ARITY: Option<u8> = Some(0);

    fn decode_args(
        args: &[RawWord],
        _heap: &RegionOwner,
        _atoms: &Arc<AtomTable>,
        _resources: &Arc<SharedColdResourceTable>,
        _nodes: &Arc<dreamvm_core_word::NodeIdentityTable>,
        _local_node: &Atom,
        _creation: u32,
    ) -> Result<Self, CoreDecodeError> {
        if args.is_empty() {
            Ok(())
        } else {
            Err(CoreDecodeError::WrongType {
                expected: "0 arguments",
                actual: "non-empty arguments",
            })
        }
    }
}

impl FunArgs for Vec<OwnedTerm> {
    const STATIC_ARITY: Option<u8> = None;

    fn decode_args(
        args: &[RawWord],
        heap: &RegionOwner,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
        nodes: &Arc<dreamvm_core_word::NodeIdentityTable>,
        local_node: &Atom,
        creation: u32,
    ) -> Result<Self, CoreDecodeError> {
        if args.is_empty() {
            return Ok(Vec::new());
        }
        let anchor = args[0];
        heap.with_turn_read(anchor, |read, _| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, atoms, &scratch)
                .with_shared_cold_table(resources)
                .with_node_table(nodes)
                .with_local_node(local_node, creation)
                .with_vm_arcs(atoms, Some(resources), Some(nodes));
            let mut out = Vec::with_capacity(args.len());
            for &w in args {
                out.push(OwnedTerm::decode_beam(&dec, read.brand(w))?);
            }
            Ok(out)
        })
        .unwrap_or(Err(CoreDecodeError::WrongType {
            expected: "callable arguments",
            actual: "unavailable turn read",
        }))
    }
}

macro_rules! impl_fun_args_tuple {
    ($arity:expr, $( $idx:tt : $ty:ident ),+ ) => {
        impl< $( $ty ),+ > FunArgs for ( $( $ty, )+ )
        where
            $( $ty: for<'a> BeamDecode<'a> + Send + 'static, )+
        {
            const STATIC_ARITY: Option<u8> = Some($arity);

            fn decode_args(
                args: &[RawWord],
                heap: &RegionOwner,
                atoms: &Arc<AtomTable>,
                resources: &Arc<SharedColdResourceTable>,
                nodes: &Arc<dreamvm_core_word::NodeIdentityTable>,
                local_node: &Atom,
                creation: u32,
            ) -> Result<Self, CoreDecodeError> {
                if args.len() != $arity as usize {
                    return Err(CoreDecodeError::WrongType {
                        expected: "matching function arity",
                        actual: "mismatched argument slice",
                    });
                }
                let anchor = args[0];
                heap.with_turn_read(anchor, |read, _| {
                    let scratch = TurnByteScratch::new();
                    let dec = TurnDecoder::new(read, atoms, &scratch)
                        .with_shared_cold_table(resources)
                        .with_node_table(nodes)
                        .with_local_node(local_node, creation)
                        .with_vm_arcs(atoms, Some(resources), Some(nodes));
                    Ok((
                        $(
                            <$ty as BeamDecode<'_>>::decode_beam(&dec, read.brand(args[$idx]))?,
                        )+
                    ))
                })
                .unwrap_or(Err(CoreDecodeError::WrongType {
                    expected: "tuple arguments",
                    actual: "unavailable turn read",
                }))
            }
        }
    };
}

impl_fun_args_tuple!(1, 0: A0);
impl_fun_args_tuple!(2, 0: A0, 1: A1);
impl_fun_args_tuple!(3, 0: A0, 1: A1, 2: A2);
impl_fun_args_tuple!(4, 0: A0, 1: A1, 2: A2, 3: A3);
impl_fun_args_tuple!(5, 0: A0, 1: A1, 2: A2, 3: A3, 4: A4);
impl_fun_args_tuple!(6, 0: A0, 1: A1, 2: A2, 3: A3, 4: A4, 5: A5);
impl_fun_args_tuple!(7, 0: A0, 1: A1, 2: A2, 3: A3, 4: A4, 5: A5, 6: A6);
impl_fun_args_tuple!(8, 0: A0, 1: A1, 2: A2, 3: A3, 4: A4, 5: A5, 6: A6, 7: A7);

/// Revocation and inspection handle for a [`Fun`].
#[derive(Clone)]
pub struct FunControl {
    callable: Arc<dyn NativeCallableObj>,
}

impl fmt::Debug for FunControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FunControl")
            .field("arity", &self.callable.arity())
            .field("uniq", &self.callable.uniq())
            .field("closed", &self.callable.is_closed())
            .finish()
    }
}

impl FunControl {
    /// Atomically fences new admissions (`error:callback_closed` on future BEAM calls)
    /// and drops idle captured state while allowing in-flight calls to finish.
    ///
    /// Captured state drops before `close` returns, except for a fun from
    /// [`Node::with_callback_scope`]: its captures are released shortly after, on
    /// another thread, and at the latest when the scope exits.
    pub fn close(&self) {
        self.callable.close();
    }

    /// Whether this callback has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.callable.is_closed()
    }
}

/// First-class BEAM-callable Rust closure (`HDR_CLOSURE` `CLOSURE_FLAG_NATIVE_FUN`).
///
/// Cloning a `Fun<Args, Out>` shares one canonical `ColdRef` identity so clones compare
/// equal (`=:=`) in Erlang/Elixir, while distinct `node.fun(...)` calls compare unequal.
pub struct Fun<Args = Vec<OwnedTerm>, Out = OwnedTerm> {
    cold: ColdRef,
    callable: Arc<dyn NativeCallableObj>,
    _marker: PhantomData<fn(Args) -> Out>,
}

impl<Args, Out> Clone for Fun<Args, Out> {
    fn clone(&self) -> Self {
        Self {
            cold: self.cold.clone(),
            callable: Arc::clone(&self.callable),
            _marker: PhantomData,
        }
    }
}

impl<Args, Out> fmt::Debug for Fun<Args, Out> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fun")
            .field("arity", &self.callable.arity())
            .field("uniq", &self.callable.uniq())
            .field("closed", &self.callable.is_closed())
            .finish()
    }
}

impl<Args, Out> Fun<Args, Out> {
    fn from_parts(cold: ColdRef, callable: Arc<dyn NativeCallableObj>) -> Self {
        Self {
            cold,
            callable,
            _marker: PhantomData,
        }
    }

    /// Expected BEAM argument count (`0..=255`).
    #[must_use]
    pub fn arity(&self) -> u8 {
        self.callable.arity()
    }

    /// 128-bit unique identifier of this native closure: this runtime's cold
    /// table id in the high 64 bits and a process-wide counter in the low
    /// bits, so it is unique within this VM process but not across runtimes.
    /// A copy encoded into another VM's table receives a fresh identifier
    /// there, and the native ETF record writes a constant kind marker plus the
    /// callable handle rather than relying on this value globally.
    #[must_use]
    pub fn uniq(&self) -> u128 {
        self.callable.uniq()
    }

    /// Returns a [`FunControl`] handle for revoking (`close()`) this closure.
    #[must_use]
    pub fn control(&self) -> FunControl {
        FunControl {
            callable: Arc::clone(&self.callable),
        }
    }

    /// Type-erases `Fun<Args, Out>` into `Fun<Vec<OwnedTerm>, OwnedTerm>` so heterogeneous
    /// closures can be stored in collections or passed dynamically. Only the Rust handle
    /// types change; the underlying callable still decodes arguments through its original
    /// `Args` contract.
    #[must_use]
    pub fn erase(self) -> Fun<Vec<OwnedTerm>, OwnedTerm> {
        Fun {
            cold: self.cold,
            callable: self.callable,
            _marker: PhantomData,
        }
    }
}

impl<Args, Out> BeamEncode for Fun<Args, Out> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mod_atom_w = sink.intern_atom_str(NATIVE_FUN_MODULE_NAME)?;
        // A `TermSink` must intern the module name as an atom word; module id 0
        // below only defends against a custom sink that violates that contract.
        debug_assert!(
            mod_atom_w.as_atom().is_some(),
            "intern_atom_str must return an atom word"
        );
        let mod_atom = mod_atom_w.as_atom().unwrap_or(0);
        let arity = self.callable.arity();
        let cold_ref = self.cold.clone();
        let callable_arc = Arc::clone(&self.callable);
        let cold_word = sink.write_cold_resource(
            move |excl| excl.alloc_native_callable(callable_arc),
            move |shared| {
                if shared.table_id() == cold_ref.table_id() {
                    cold_ref
                } else {
                    unavailable_in(shared, arity)
                }
            },
        )?;
        let packed = (u64::from(mod_atom) << 32) | u64::from(arity);
        sink.write_boxed_words(&[
            RawWord::closure_header(1, CLOSURE_FLAG_NATIVE_FUN),
            RawWord(packed),
            cold_word,
        ])
    }
}

/// The stand-in for a fun encoded into another VM's table: same arity, raising
/// `callback_unavailable` when called there.
fn unavailable_in(shared: &SharedColdResourceTable, arity: u8) -> ColdRef {
    shared.alloc_native_callable(Arc::new(UnavailableCallable {
        arity,
        uniq: alloc_uniq128(shared.table_id()),
    }))
}

impl<Args: FunArgs, Out> dreamvm_nif::ImportResultPolicy for Fun<Args, Out> {
    type Value = Self;
    type Error = core::convert::Infallible;

    fn decode_reply(
        reply: dreamvm_nif::imports::ImportReply,
    ) -> Result<Self, dreamvm_nif::ImportError> {
        dreamvm_nif::imports::decode_import_reply(reply)
    }
}

impl<'turn, Args: FunArgs, Out> BeamDecode<'turn> for Fun<Args, Out> {
    fn decode_beam(
        dec: &TurnDecoder<'turn, '_>,
        word: BrandWord<'_>,
    ) -> Result<Self, CoreDecodeError> {
        let raw = word.raw();
        if raw.tag() != TAG_BOXED {
            return Err(CoreDecodeError::WrongType {
                expected: "native fun",
                actual: "non-boxed term",
            });
        }
        let read = dec.read();
        let s = read.space_slice(raw.0);
        let idx = raw.ptr_index();
        let hdr = s
            .get(idx)
            .ok_or(CoreDecodeError::WrongType {
                expected: "native fun",
                actual: "invalid pointer",
            })?
            .0;
        let flags = ((hdr >> 7) & 0xFF) as u8;
        if (hdr & HDR_SUBTAG_MASK) != HDR_CLOSURE || (flags & CLOSURE_FLAG_NATIVE_FUN) == 0 {
            return Err(CoreDecodeError::WrongType {
                expected: "native fun",
                actual: "non-native closure",
            });
        }
        let packed = s
            .get(idx + 1)
            .ok_or(CoreDecodeError::WrongType {
                expected: "native fun",
                actual: "truncated closure",
            })?
            .0;
        let arity = (packed & 0xFF) as u8;
        if let Some(exp) = Args::STATIC_ARITY
            && exp != arity
        {
            return Err(CoreDecodeError::WrongType {
                expected: "matching native fun arity",
                actual: "arity mismatch",
            });
        }
        let handle_w = *s.get(idx + 2).ok_or(CoreDecodeError::WrongType {
            expected: "native fun",
            actual: "missing cold handle",
        })?;
        let id: ColdHandleId =
            read_cold_handle(read, read.brand(handle_w)).ok_or(CoreDecodeError::WrongType {
                expected: "live native fun handle",
                actual: "closed or remote fun handle",
            })?;
        let dreamvm_nif::core_codec::ColdTableRef::Shared(tbl) = dec.resources() else {
            return Err(CoreDecodeError::WrongType {
                expected: "shared cold resource table",
                actual: "missing resource table",
            });
        };
        let cold = tbl.custody(id).ok_or(CoreDecodeError::WrongType {
            expected: "live native fun",
            actual: "retired native fun",
        })?;
        let callable = tbl.get_native_callable(id.slot_idx, id.generation).ok_or(
            CoreDecodeError::WrongType {
                expected: "live native callable",
                actual: "retired native callable",
            },
        )?;
        Ok(Self::from_parts(cold, callable))
    }
}

// ============================================================================
// Same-Pid Async `CallbackCtx`
// ============================================================================

/// Execution context handed to [`Node::fun_async`] callbacks, running on the
/// **exact same BEAM `Pid`** as the invoking caller (`self()`, `pdict`, and Cranelift
/// JIT eligibility preserved across repeated `.await` points).
#[derive(Clone)]
pub struct CallbackCtx {
    core: CoreAsyncCtx,
    node: Node,
}

impl CallbackCtx {
    /// Invoking actor's canonical [`Pid`].
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.core.pid()
    }

    /// Owning [`Node`] handle.
    #[must_use]
    pub const fn node(&self) -> &Node {
        &self.node
    }

    /// Suspends asynchronously for `duration` on the actor's timer wheel.
    pub async fn sleep(&self, duration: Duration) {
        self.core.sleep(duration).await;
    }

    /// Calls `M:F(Args)` on **this exact `Pid`** (Cranelift JIT-eligible).
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if BEAM execution is unavailable or codec conversion fails.
    pub fn apply<'ctx, Resp>(
        &'ctx self,
        module: &str,
        function: &str,
        args: impl dreamvm_nif::EvalArgs,
    ) -> impl std::future::Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.core.apply(module, function, args)
    }

    /// Calls `M:F(Args)` on **this exact `Pid`**, catching BEAM exceptions (`throw`/`error`/`exit`).
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if BEAM execution is unavailable, target raises, or codecs fail.
    pub fn apply_caught<'ctx, Resp>(
        &'ctx self,
        module: &str,
        function: &str,
        args: impl dreamvm_nif::EvalArgs,
    ) -> impl std::future::Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.core.apply_caught(module, function, args)
    }

    /// Calls `M:F(Args)` on **this exact `Pid`** using a heterogeneous [`EvalArgs`](dreamvm_nif::EvalArgs)
    /// tuple (`()`, `(a0,)`, ..., up to 16-tuples), checking `args.arity() == target.arity`
    /// **before** encoding a single word and encoding borrowed arguments synchronously before awaiting.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] on arity mismatch, unavailable BEAM runtime, caught exception,
    /// encode failure, or source-preserving [`DecodeFailure`](dreamvm_nif::DecodeFailure).
    pub fn apply_mfa_caught<'ctx, Resp>(
        &'ctx self,
        target: impl core::borrow::Borrow<erly_symbols::Mfa>,
        cohort: impl dreamvm_nif::EvalArgs,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.core.apply_mfa_caught(target, cohort)
    }

    /// Reads `get(Key)` from the invoking actor's process dictionary.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if the stored term fails to decode as `V`.
    pub async fn pdict_get<V>(&self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'a> BeamDecode<'a>,
    {
        self.core.pdict_get(key).await
    }

    /// Writes `put(Key, Val)` in the invoking actor's process dictionary.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on encode or decode failure.
    pub async fn pdict_put<V, Prev>(&self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: BeamEncode,
        Prev: for<'a> BeamDecode<'a>,
    {
        self.core.pdict_put(key, val).await
    }

    /// Sends a fire-and-forget message from this actor's `Pid`.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if destination resolution or encoding fails.
    pub fn send<M: BeamEncode>(
        &self,
        target: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), SendError> {
        self.core.send(target, &msg)
    }

    /// Creates a child stateless Captured Rust Fun attributed to this actor's `Pid`.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped.
    pub fn fun<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Args) -> R + Send + Sync + 'static,
    {
        self.node.fun_with_creator(self.core.raw_pid(), f)
    }
}

impl dreamvm_nif::imports::ImportArgumentEncoder for CallbackCtx {
    fn begin_import_args(
        &self,
        arity: usize,
    ) -> Result<dreamvm_nif::imports::ImportArgBuilder<'_>, dreamvm_nif::ImportError> {
        self.node.begin_import_args(arity)
    }

    fn encode_import_arg<T: BeamEncode>(
        &self,
        value: &T,
    ) -> Result<DetachedTermSlab, dreamvm_nif::ImportError> {
        self.node.encode_import_arg(value)
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for CallbackCtx {
    fn check_process_import_available(&self) -> Result<(), dreamvm_nif::ImportError> {
        #[cfg(feature = "beam-core")]
        {
            if !matches!(
                self.node.core().inner.backend,
                crate::core_host::homes::CorePoolBackend::Native(_)
            ) {
                return Ok(());
            }
        }
        Err(dreamvm_nif::ImportError::Unavailable)
    }
}

impl dreamvm_nif::imports::AsyncProcessImportHost for CallbackCtx {
    #[allow(clippy::manual_async_fn)]
    fn invoke_process_import(
        &mut self,
        registration: &'static dreamvm_nif::imports::BeamModuleImportDeclaration,
        args: dreamvm_nif::imports::ImportArgPack,
    ) -> impl Future<Output = Result<dreamvm_nif::imports::ImportReply, dreamvm_nif::ImportError>>
    + Send
    + '_ {
        async move {
            #[cfg(not(feature = "beam-core"))]
            {
                let _ = (registration, args);
                Err(dreamvm_nif::ImportError::Unavailable)
            }
            #[cfg(feature = "beam-core")]
            {
                let reply = self
                    .core
                    .apply_packed_caught::<OwnedTerm>(
                        registration.module,
                        registration.function,
                        &args,
                    )
                    .await;
                crate::sdk::process_import_reply_pub(&self.node, registration, reply)
            }
        }
    }
}

// ============================================================================
// Concrete `NativeCallableObj` Implementations (Modes 1..=5)
// ============================================================================

struct UnavailableCallable {
    arity: u8,
    uniq: u128,
}

impl NativeCallableObj for UnavailableCallable {
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        RawWord::local_pid(0, 1, 0)
    }
    fn close(&self) {}
    fn is_closed(&self) -> bool {
        true
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        _args: &[RawWord],
        _heap: &mut RegionOwner,
        _atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        NativeCallableResult::Unavailable
    }
}

/// Mode 1: Shared stateless/immutable `Fn + Send + Sync + 'static`.
struct SharedFnCallable<Args, Out, R, F> {
    arity: u8,
    uniq: u128,
    creator_pid: RawWord,
    closed: AtomicBool,
    inner: Arc<CoreNodeInner>,
    body: Mutex<Option<Arc<F>>>,
    _marker: PhantomData<fn(Args) -> (Out, R)>,
}

impl<Args, Out, R, F> NativeCallableObj for SharedFnCallable<Args, Out, R, F>
where
    Args: FunArgs,
    Out: BeamEncode + Send + 'static,
    R: IntoCallbackReturn<Out> + 'static,
    F: Fn(Args) -> R + Send + Sync + 'static,
{
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        self.creator_pid
    }
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let taken = self.body.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(taken);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        if self.closed.load(Ordering::Acquire) {
            return NativeCallableResult::Closed;
        }
        let Some(f_arc) = self.body.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return NativeCallableResult::Closed;
        };
        let Ok(decoded) = Args::decode_args(
            args,
            heap,
            &self.inner.atoms,
            &self.inner.resources,
            &self.inner.nodes,
            &self.inner.node_atom,
            self.inner.creation(),
        ) else {
            return NativeCallableResult::Raised {
                class_atom: ATOM_ERROR,
                reason: RawWord::atom(ATOM_BADARG),
            };
        };
        match catch_unwind(AssertUnwindSafe(|| (f_arc)(decoded).into_callback_result())) {
            Ok(Ok(out)) => match self.inner.encode_on(&out, heap) {
                Ok(w) => NativeCallableResult::Returned(w),
                Err(_) => NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason: RawWord::atom(atoms.intern("system_limit")),
                },
            },
            Ok(Err(cb_err)) => cb_err.into_callable_result(heap, &self.inner),
            Err(panic_payload) => {
                let det = rust_panic_exit_reason(heap, atoms, &*panic_payload);
                let reason = det.materialize_into(heap);
                NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason,
                }
            }
        }
    }
}

/// Mode 2: Same-pid async `node.fun_async`.
type BoxedAsyncCb<Args, Out> = Arc<
    dyn Fn(
            CallbackCtx,
            Args,
        ) -> Pin<Box<dyn Future<Output = Result<Out, CallbackError>> + Send + 'static>>
        + Send
        + Sync
        + 'static,
>;

struct AsyncFnCallable<Args, Out> {
    arity: u8,
    uniq: u128,
    creator_pid: RawWord,
    closed: AtomicBool,
    node: Node,
    body: Mutex<Option<BoxedAsyncCb<Args, Out>>>,
}

impl<Args, Out> NativeCallableObj for AsyncFnCallable<Args, Out>
where
    Args: FunArgs,
    Out: BeamEncode + Send + 'static,
{
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        self.creator_pid
    }
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let taken = self.body.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(taken);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    fn is_reentrant_async(&self) -> bool {
        true
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        if self.closed.load(Ordering::Acquire) {
            return NativeCallableResult::Closed;
        }
        let Some(f_arc) = self.body.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return NativeCallableResult::Closed;
        };
        let n = &self.node.core.inner;
        let Ok(decoded) = Args::decode_args(
            args,
            heap,
            &n.atoms,
            &n.resources,
            &n.nodes,
            &n.node_atom,
            n.creation(),
        ) else {
            return NativeCallableResult::Raised {
                class_atom: ATOM_ERROR,
                reason: RawWord::atom(ATOM_BADARG),
            };
        };
        let node_clone = self.node.clone();
        let inner_arc = Arc::clone(&self.node.core.inner);
        let starter: BoxedAsyncFunFactory = Box::new(move |raw_pid, dir, outcome_slot| {
            CoreAsyncCtx::build_callback_future_home(
                Arc::clone(&inner_arc),
                raw_pid,
                dir,
                outcome_slot,
                move |core_ctx| {
                    let cb_ctx = CallbackCtx {
                        core: core_ctx,
                        node: node_clone,
                    };
                    let fut = (f_arc)(cb_ctx, decoded);
                    async move {
                        match fut.await {
                            Ok(out_val) => {
                                let mut temp = RegionOwner::with_capacity(64, 8);
                                match inner_arc.encode_on(&out_val, &mut temp) {
                                    Ok(w) => AsyncFunOutcome::Returned(DetachedTerm::from_owner(
                                        &mut temp, w,
                                    )),
                                    Err(_) => AsyncFunOutcome::Raised {
                                        class_atom: ATOM_ERROR,
                                        reason: DetachedTerm::immediate(RawWord::atom(
                                            inner_arc.atoms.intern("system_limit"),
                                        )),
                                        stacktrace: None,
                                        error_info_module: None,
                                    },
                                }
                            }
                            Err(cb_err) => cb_err.into_async_outcome(&inner_arc),
                        }
                    }
                },
            )
        });
        NativeCallableResult::ParkAsync(Box::new(starter))
    }
}

/// Mode 3: Stateful `FnMut + Send + 'static` (supports `!Sync` state via short `Mutex` custody take).
enum MutCustody<F> {
    Idle(F),
    /// A call is running the body; `close_requested` drops it once that call returns.
    InUse {
        close_requested: bool,
    },
    Poisoned,
    Closed,
}

impl<F> MutCustody<F> {
    /// Why a new call cannot take the body now, if it cannot.
    fn refusal(&self) -> Option<NativeCallableResult> {
        match self {
            Self::Idle(_) => None,
            Self::InUse {
                close_requested: false,
            } => Some(NativeCallableResult::Busy),
            Self::Poisoned => Some(NativeCallableResult::Poisoned),
            Self::Closed
            | Self::InUse {
                close_requested: true,
            } => Some(NativeCallableResult::Closed),
        }
    }
}

struct MutFnCallable<Args, Out, R, F> {
    arity: u8,
    uniq: u128,
    creator_pid: RawWord,
    inner: Arc<CoreNodeInner>,
    state: Mutex<MutCustody<F>>,
    _marker: PhantomData<fn(Args) -> (Out, R)>,
}

impl<Args, Out, R, F> NativeCallableObj for MutFnCallable<Args, Out, R, F>
where
    Args: FunArgs,
    Out: BeamEncode + Send + 'static,
    R: IntoCallbackReturn<Out> + 'static,
    F: FnMut(Args) -> R + Send + 'static,
{
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        self.creator_pid
    }
    fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let released = match &mut *guard {
            MutCustody::InUse { close_requested } => {
                *close_requested = true;
                None
            }
            MutCustody::Idle(_) | MutCustody::Poisoned => {
                Some(core::mem::replace(&mut *guard, MutCustody::Closed))
            }
            MutCustody::Closed => None,
        };
        drop(guard);
        // Idle captures drop outside the lock, so their destructors may use
        // this fun's control handle.
        drop(released);
    }
    fn is_closed(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            *guard,
            MutCustody::Closed
                | MutCustody::InUse {
                    close_requested: true
                }
        )
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        // A closed, poisoned, or running body refuses before argument decoding.
        // The scheduler turn never waits: a call made while the body runs, from
        // this process or another, raises `callback_busy`.
        if let Some(refusal) = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refusal()
        {
            return refusal;
        }
        // Decode before taking custody so badarg never mutates or poisons state.
        let Ok(decoded) = Args::decode_args(
            args,
            heap,
            &self.inner.atoms,
            &self.inner.resources,
            &self.inner.nodes,
            &self.inner.node_atom,
            self.inner.creation(),
        ) else {
            return NativeCallableResult::Raised {
                class_atom: ATOM_ERROR,
                reason: RawWord::atom(ATOM_BADARG),
            };
        };

        // Short custody take: never holds `self.state` while running user code.
        let mut f = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(refusal) = guard.refusal() {
                return refusal;
            }
            match core::mem::replace(
                &mut *guard,
                MutCustody::InUse {
                    close_requested: false,
                },
            ) {
                MutCustody::Idle(taken) => taken,
                _ => unreachable!("refusal() admits only an idle body"),
            }
        };

        let run_res = catch_unwind(AssertUnwindSafe(|| f(decoded).into_callback_result()));

        // Settle custody; a close requested while the body ran wins over idle
        // and poisoned alike.
        let panicked = run_res.is_err();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let close_requested = matches!(
                *guard,
                MutCustody::InUse {
                    close_requested: true
                }
            );
            *guard = if close_requested {
                MutCustody::Closed
            } else if panicked {
                MutCustody::Poisoned
            } else {
                MutCustody::Idle(f)
            };
        }

        match run_res {
            Ok(Ok(out)) => match self.inner.encode_on(&out, heap) {
                Ok(w) => NativeCallableResult::Returned(w),
                Err(_) => NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason: RawWord::atom(atoms.intern("system_limit")),
                },
            },
            Ok(Err(cb_err)) => cb_err.into_callable_result(heap, &self.inner),
            Err(panic_payload) => {
                let det = rust_panic_exit_reason(heap, atoms, &*panic_payload);
                let reason = det.materialize_into(heap);
                NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason,
                }
            }
        }
    }
}

/// Mode 4: Single-shot `FnOnce + Send + 'static`.
enum OnceCustody<F> {
    Available(F),
    Consumed,
    Closed,
}

struct OnceFnCallable<Args, Out, R, F> {
    arity: u8,
    uniq: u128,
    creator_pid: RawWord,
    inner: Arc<CoreNodeInner>,
    state: Mutex<OnceCustody<F>>,
    _marker: PhantomData<fn(Args) -> (Out, R)>,
}

impl<Args, Out, R, F> NativeCallableObj for OnceFnCallable<Args, Out, R, F>
where
    Args: FunArgs,
    Out: BeamEncode + Send + 'static,
    R: IntoCallbackReturn<Out> + 'static,
    F: FnOnce(Args) -> R + Send + 'static,
{
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        self.creator_pid
    }
    fn close(&self) {
        let taken = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, OnceCustody::Available(_)) {
                Some(core::mem::replace(&mut *guard, OnceCustody::Closed))
            } else {
                None
            }
        };
        drop(taken);
    }
    fn is_closed(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(*guard, OnceCustody::Closed)
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        // Arity was already checked in `exec_call_fun_impl`; now check `BeamDecode` BEFORE
        // claiming the `FnOnce` body! First verify it hasn't already been consumed/closed:
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match *guard {
                OnceCustody::Closed => return NativeCallableResult::Closed,
                OnceCustody::Consumed => return NativeCallableResult::Consumed,
                OnceCustody::Available(_) => {}
            }
        }
        let Ok(decoded) = Args::decode_args(
            args,
            heap,
            &self.inner.atoms,
            &self.inner.resources,
            &self.inner.nodes,
            &self.inner.node_atom,
            self.inner.creation(),
        ) else {
            return NativeCallableResult::Raised {
                class_atom: ATOM_ERROR,
                reason: RawWord::atom(ATOM_BADARG),
            };
        };

        let f = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match core::mem::replace(&mut *guard, OnceCustody::Consumed) {
                OnceCustody::Available(f) => f,
                OnceCustody::Consumed => return NativeCallableResult::Consumed,
                OnceCustody::Closed => {
                    *guard = OnceCustody::Closed;
                    return NativeCallableResult::Closed;
                }
            }
        };

        match catch_unwind(AssertUnwindSafe(|| f(decoded).into_callback_result())) {
            Ok(Ok(out)) => match self.inner.encode_on(&out, heap) {
                Ok(w) => NativeCallableResult::Returned(w),
                Err(_) => NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason: RawWord::atom(atoms.intern("system_limit")),
                },
            },
            Ok(Err(cb_err)) => cb_err.into_callable_result(heap, &self.inner),
            Err(panic_payload) => {
                let det = rust_panic_exit_reason(heap, atoms, &*panic_payload);
                let reason = det.materialize_into(heap);
                NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason,
                }
            }
        }
    }
}

// ============================================================================
// Mode 5: Zero-Unsafe Scoped Callbacks (`Node::with_callback_scope`)
// ============================================================================

enum ScopeReply {
    Returned(DetachedTermSlab),
    Err(CallbackError),
    /// The callback's return value could not be encoded (`error:system_limit`).
    SystemLimit,
    Panicked(String),
    Busy,
    Closed,
}

struct ScopeLeaveGuard(Arc<ScopeGate>);
impl Drop for ScopeLeaveGuard {
    fn drop(&mut self) {
        self.0.leave();
    }
}

struct ScopeCallReq {
    slot_idx: usize,
    arg_slabs: Vec<DetachedTermSlab>,
    reply_tx: crate::oneshot::OneshotSender<ScopeReply>,
    _leave: ScopeLeaveGuard,
}

enum ScopeEvent {
    Invoke(ScopeCallReq),
    /// One scoped fun was closed: drop its handler now, or when its running call returns.
    Close(usize),
    Shutdown,
}

enum ScopeSlotCustody<'scope> {
    Idle(ScopedHandler<'scope>),
    /// A worker was started for one call and will take the handler.
    Dispatched(ScopedHandler<'scope>),
    Busy,
    Closed,
}

/// Why a scoped call was refused before a worker started.
enum Refused {
    Busy,
    Closed,
}

impl From<Refused> for ScopeReply {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Busy => Self::Busy,
            Refused::Closed => Self::Closed,
        }
    }
}

struct ScopeSlotTable<'scope> {
    slots: Mutex<Vec<ScopeSlotCustody<'scope>>>,
}

impl<'scope> ScopeSlotTable<'scope> {
    fn new() -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<ScopeSlotCustody<'scope>>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_all(&self) {
        let released = core::mem::take(&mut *self.lock());
        drop(released);
    }

    fn register(&self, slot_idx: usize, handler: ScopedHandler<'scope>) {
        let mut guard = self.lock();
        while guard.len() <= slot_idx {
            guard.push(ScopeSlotCustody::Closed);
        }
        guard[slot_idx] = ScopeSlotCustody::Idle(handler);
    }

    /// Claims the slot's handler for one call before a worker starts, or says
    /// why the call cannot run: its previous call is still running, or it is closed.
    fn dispatch(&self, slot_idx: usize) -> Result<(), Refused> {
        let mut guard = self.lock();
        match guard.get_mut(slot_idx) {
            Some(slot @ ScopeSlotCustody::Idle(_)) => {
                let ScopeSlotCustody::Idle(h) = core::mem::replace(slot, ScopeSlotCustody::Busy)
                else {
                    unreachable!()
                };
                *slot = ScopeSlotCustody::Dispatched(h);
                Ok(())
            }
            Some(ScopeSlotCustody::Dispatched(_) | ScopeSlotCustody::Busy) => Err(Refused::Busy),
            None | Some(ScopeSlotCustody::Closed) => Err(Refused::Closed),
        }
    }

    /// Returns a dispatched handler whose worker could not start.
    fn undispatch(&self, slot_idx: usize) {
        let mut guard = self.lock();
        if let Some(slot @ ScopeSlotCustody::Dispatched(_)) = guard.get_mut(slot_idx) {
            let ScopeSlotCustody::Dispatched(h) = core::mem::replace(slot, ScopeSlotCustody::Busy)
            else {
                unreachable!()
            };
            *slot = ScopeSlotCustody::Idle(h);
        }
    }

    /// Runs the call `dispatch` admitted, on its worker thread.
    fn run_slot(&self, slot_idx: usize, arg_slabs: &[DetachedTermSlab]) -> ScopeReply {
        let handler = {
            let mut guard = self.lock();
            match guard.get_mut(slot_idx) {
                Some(slot @ ScopeSlotCustody::Dispatched(_)) => {
                    let ScopeSlotCustody::Dispatched(h) =
                        core::mem::replace(slot, ScopeSlotCustody::Busy)
                    else {
                        unreachable!()
                    };
                    h
                }
                // Closed after the call was admitted.
                _ => return ScopeReply::Closed,
            }
        };
        let rep = handler(arg_slabs);
        let mut guard = self.lock();
        let released = match guard.get_mut(slot_idx) {
            Some(slot @ ScopeSlotCustody::Busy) => {
                *slot = ScopeSlotCustody::Idle(handler);
                None
            }
            // Closed while the call ran: its captures go now.
            _ => Some(handler),
        };
        drop(guard);
        drop(released);
        rep
    }

    fn close_slot(&self, slot_idx: usize) {
        let released = self
            .lock()
            .get_mut(slot_idx)
            .map(|slot| core::mem::replace(slot, ScopeSlotCustody::Closed));
        // An idle handler and its captures drop here, outside the lock; a
        // running call finds the slot closed and drops its handler on return.
        drop(released);
    }
}

struct ScopeGate {
    /// High bit (`CLOSED_BIT`) marks the gate closed; lower bits hold the live in-flight count.
    /// Combining both in one atomic word eliminates cross-variable Dekker reordering.
    state: AtomicUsize,
    done_mtx: Mutex<()>,
    done_cv: Condvar,
}

impl ScopeGate {
    const CLOSED_BIT: usize = usize::MAX ^ (usize::MAX >> 1);

    fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            done_mtx: Mutex::new(()),
            done_cv: Condvar::new(),
        }
    }

    fn try_enter(&self) -> bool {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if (cur & Self::CLOSED_BIT) != 0 {
                return false;
            }
            let next = cur + 1;
            debug_assert!((next & Self::CLOSED_BIT) == 0, "ScopeGate count overflow");
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(observed) => cur = observed,
            }
        }
    }

    fn leave(&self) {
        let prev = self.state.fetch_sub(1, Ordering::AcqRel);
        if (prev & !Self::CLOSED_BIT) == 1 && (prev & Self::CLOSED_BIT) != 0 {
            let _g = self.done_mtx.lock().unwrap_or_else(|e| e.into_inner());
            self.done_cv.notify_all();
        }
    }

    fn is_closed(&self) -> bool {
        (self.state.load(Ordering::Acquire) & Self::CLOSED_BIT) != 0
    }

    fn fence_and_drain(&self) {
        self.state.fetch_or(Self::CLOSED_BIT, Ordering::AcqRel);
        let mut guard = self.done_mtx.lock().unwrap_or_else(|e| e.into_inner());
        while (self.state.load(Ordering::Acquire) & !Self::CLOSED_BIT) > 0 {
            guard = self.done_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct ScopedProxyCallable {
    arity: u8,
    uniq: u128,
    creator_pid: RawWord,
    slot_idx: usize,
    local_closed: AtomicBool,
    gate: Arc<ScopeGate>,
    event_tx: Mutex<Option<mpsc::Sender<ScopeEvent>>>,
    inner: Arc<CoreNodeInner>,
}

impl NativeCallableObj for ScopedProxyCallable {
    fn arity(&self) -> u8 {
        self.arity
    }
    fn uniq(&self) -> u128 {
        self.uniq
    }
    fn creator_pid(&self) -> RawWord {
        self.creator_pid
    }
    fn close(&self) {
        self.local_closed.store(true, Ordering::Release);
        if let Some(tx) = self
            .event_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            // The scope has already ended if this fails; its table is cleared.
            let _ = tx.send(ScopeEvent::Close(self.slot_idx));
        }
    }
    fn is_closed(&self) -> bool {
        self.local_closed.load(Ordering::Acquire) || self.gate.is_closed()
    }
    fn is_reentrant_async(&self) -> bool {
        true
    }
    fn invoke(
        &self,
        _caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
        _resources: &SharedColdResourceTable,
    ) -> NativeCallableResult {
        if self.local_closed.load(Ordering::Acquire) || !self.gate.try_enter() {
            return NativeCallableResult::Closed;
        }
        let leave_guard = ScopeLeaveGuard(Arc::clone(&self.gate));

        let Some(tx) = self
            .event_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return NativeCallableResult::Closed;
        };

        let mut arg_slabs = Vec::with_capacity(args.len());
        for &w in args {
            let det = DetachedTerm::from_owner(heap, w);
            let Some(slab) = crate::sdk::detached_to_slab(&det) else {
                return NativeCallableResult::Raised {
                    class_atom: ATOM_ERROR,
                    reason: RawWord::atom(ATOM_BADARG),
                };
            };
            arg_slabs.push(slab);
        }

        let (reply_tx, reply_rx) = crate::oneshot::channel();
        if tx
            .send(ScopeEvent::Invoke(ScopeCallReq {
                slot_idx: self.slot_idx,
                arg_slabs,
                reply_tx,
                _leave: leave_guard,
            }))
            .is_err()
        {
            return NativeCallableResult::Closed;
        }

        let inner_arc = Arc::clone(&self.inner);
        let starter: BoxedAsyncFunFactory = Box::new(move |raw_pid, dir, outcome_slot| {
            CoreAsyncCtx::build_callback_future_home(
                Arc::clone(&inner_arc),
                raw_pid,
                dir,
                outcome_slot,
                move |_core_ctx| async move {
                    let Ok(reply) = reply_rx.await else {
                        return AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: DetachedTerm::immediate(RawWord::atom(
                                inner_arc.atoms.intern("callback_closed"),
                            )),
                            stacktrace: None,
                            error_info_module: None,
                        };
                    };
                    match reply {
                        ScopeReply::Returned(slab) => {
                            let mut temp =
                                RegionOwner::with_capacity(slab.words.len().saturating_add(16), 8);
                            let Some((Ok(mut root), ov)) =
                                temp.with_heap_mut(|hm| slab.copy_into_heap(hm))
                            else {
                                return AsyncFunOutcome::Raised {
                                    class_atom: ATOM_ERROR,
                                    reason: DetachedTerm::immediate(RawWord::atom(
                                        inner_arc.atoms.intern("system_limit"),
                                    )),
                                    stacktrace: None,
                                    error_info_module: None,
                                };
                            };
                            if let Some(ov_ref) = ov {
                                let mut roots = [root];
                                temp.collect_minor(&mut roots, Some(&ov_ref));
                                root = roots[0];
                            }
                            AsyncFunOutcome::Returned(DetachedTerm::from_owner(&mut temp, root))
                        }
                        ScopeReply::Err(cb_err) => cb_err.into_async_outcome(&inner_arc),
                        ScopeReply::SystemLimit => async_system_limit(&inner_arc.atoms),
                        ScopeReply::Panicked(msg) => {
                            let tup = (
                                Atom::known("rust_panic"),
                                dreamvm_nif::Bytes::from(msg.into_bytes()),
                            );
                            let mut temp = RegionOwner::with_capacity(64, 4);
                            let reason = inner_arc.encode_on(&tup, &mut temp).map_or_else(
                                |_| DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                                |w| DetachedTerm::from_owner(&mut temp, w),
                            );
                            AsyncFunOutcome::Raised {
                                class_atom: ATOM_ERROR,
                                reason,
                                stacktrace: None,
                                error_info_module: None,
                            }
                        }
                        ScopeReply::Busy => AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: DetachedTerm::immediate(RawWord::atom(
                                inner_arc.atoms.intern("callback_busy"),
                            )),
                            stacktrace: None,
                            error_info_module: None,
                        },
                        ScopeReply::Closed => AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: DetachedTerm::immediate(RawWord::atom(
                                inner_arc.atoms.intern("callback_closed"),
                            )),
                            stacktrace: None,
                            error_info_module: None,
                        },
                    }
                },
            )
        });
        NativeCallableResult::ParkAsync(Box::new(starter))
    }
}

type ScopedHandler<'scope> = Box<dyn Fn(&[DetachedTermSlab]) -> ScopeReply + Send + 'scope>;

/// Scope handle passed to [`Node::with_callback_scope`], allowing closures to borrow
/// stack locals for `'scope` with zero `unsafe`.
pub struct CallbackScope<'scope> {
    node: Node,
    gate: Arc<ScopeGate>,
    table: Arc<ScopeSlotTable<'scope>>,
    event_tx: mpsc::Sender<ScopeEvent>,
    next_slot: AtomicUsize,
}

impl<'scope> CallbackScope<'scope> {
    /// Registers a `'scope`-borrowing Rust closure callable from BEAM until the scope exits.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent. A scoped
    /// closure takes a fixed-arity tuple such as `(A,)` or `(A, B)`; only a shared
    /// `'static` closure can take `Vec<OwnedTerm>` through [`Node::fun_arity`].
    pub fn fun<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'scope,
        F: Fn(Args) -> R + Send + 'scope,
    {
        let inner = &self.node.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity = Args::STATIC_ARITY.ok_or(CallbackError::ArityNotStatic)?;
        let inner_arc = Arc::clone(inner);
        let handler: ScopedHandler<'scope> = Box::new(move |slabs: &[DetachedTermSlab]| {
            let mut temp = RegionOwner::with_capacity(64, 8);
            let mut words = Vec::with_capacity(slabs.len());
            for s in slabs {
                let Some((Ok(mut w), ov)) = temp.with_heap_mut(|hm| s.copy_into_heap(hm)) else {
                    return ScopeReply::Err(CallbackError::BadArg);
                };
                if let Some(ov_ref) = ov {
                    words.push(w);
                    temp.collect_minor(&mut words, Some(&ov_ref));
                    w = words.pop().unwrap_or(w);
                }
                words.push(w);
            }
            let Ok(decoded) = Args::decode_args(
                &words,
                &temp,
                &inner_arc.atoms,
                &inner_arc.resources,
                &inner_arc.nodes,
                &inner_arc.node_atom,
                inner_arc.creation(),
            ) else {
                return ScopeReply::Err(CallbackError::BadArg);
            };
            match catch_unwind(AssertUnwindSafe(|| f(decoded).into_callback_result())) {
                Ok(Ok(out_val)) => match encode_to_detached_slab_with_node(
                    &out_val,
                    Arc::clone(&inner_arc.atoms),
                    Some(Arc::clone(&inner_arc.resources)),
                    Some(&inner_arc.nodes),
                    &inner_arc.node_atom,
                    inner_arc.creation(),
                ) {
                    Ok(slab) => ScopeReply::Returned(slab),
                    Err(_) => ScopeReply::SystemLimit,
                },
                Ok(Err(cb_err)) => ScopeReply::Err(cb_err),
                Err(payload) => {
                    let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                        (*s).to_owned()
                    } else if let Some(s) = payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "scoped callback panicked".to_owned()
                    };
                    ScopeReply::Panicked(msg)
                }
            }
        });

        let slot_idx = self.next_slot.fetch_add(1, Ordering::Relaxed);
        self.table.register(slot_idx, handler);

        let callable: Arc<dyn NativeCallableObj> = Arc::new(ScopedProxyCallable {
            arity,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid: RawWord::local_pid(0, 1, 0),
            slot_idx,
            local_closed: AtomicBool::new(false),
            gate: Arc::clone(&self.gate),
            event_tx: Mutex::new(Some(self.event_tx.clone())),
            inner: Arc::clone(inner),
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }
}

// ============================================================================
// Public Constructors on `Node`, `AsyncCtx`, and `ServiceContext`
// ============================================================================

impl Node {
    /// Encodes any [`BeamEncode`] value (including [`Fun`] closures and [`dreamvm_resources::Resource`]
    /// handles) into a VM-bound [`OwnedTerm`] preserving this node's atom, resource, and node tables.
    ///
    /// A [`Fun`] whose captures belong to a different VM's cold table encodes as
    /// an unavailable stand-in that raises `error:callback_unavailable` when
    /// called from that VM; same-table closures keep their live callable.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if `value` fails encoding (such as a non-finite float).
    pub fn encode_term<T: BeamEncode>(&self, value: &T) -> Result<OwnedTerm, CoreEncodeError> {
        let n = &self.core.inner;
        let slab = encode_to_detached_slab_with_node(
            value,
            Arc::clone(&n.atoms),
            Some(Arc::clone(&n.resources)),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )?;
        Ok(OwnedTerm::from_vm_slab(
            slab,
            Arc::clone(&n.atoms),
            Some(Arc::clone(&n.resources)),
            Some(Arc::clone(&n.nodes)),
            n.node_atom.clone(),
            n.creation(),
        ))
    }

    pub(crate) fn fun_with_creator<Args, Out, R, F>(
        &self,
        creator_pid: RawWord,
        f: F,
    ) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Args) -> R + Send + Sync + 'static,
    {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity = Args::STATIC_ARITY.ok_or(CallbackError::ArityNotStatic)?;
        let callable: Arc<dyn NativeCallableObj> = Arc::new(SharedFnCallable {
            arity,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid,
            closed: AtomicBool::new(false),
            inner: Arc::clone(inner),
            body: Mutex::new(Some(Arc::new(f))),
            _marker: PhantomData,
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }

    /// Creates a shared stateless/immutable BEAM-callable Rust closure (`Fn + Send + Sync + 'static`).
    ///
    /// Reflection (`fun_info(F, pid)`) attributes this closure to a fixed
    /// placeholder pid that prints as `<0.0.1>`: host-created callbacks have no
    /// creating BEAM process. The `AsyncCtx`/`ServiceContext` constructors
    /// attribute to their owning process instead, and [`Self::fun_async`] runs
    /// on the invoking actor's pid; creator attribution is separate from the
    /// actor that executes a callback body.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Args) -> R + Send + Sync + 'static,
    {
        self.fun_with_creator(RawWord::local_pid(0, 1, 0), f)
    }

    /// Creates a shared Rust closure with an explicit runtime arity (`0..=255`), receiving
    /// `Vec<OwnedTerm>` arguments. Supports full 255-argument closures without `.beam` wrappers.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::ArityOutOfRange`] if `arity > 255` or [`CallbackError::VmStopped`].
    pub fn fun_arity<Out, R, F>(
        &self,
        arity: usize,
        f: F,
    ) -> Result<Fun<Vec<OwnedTerm>, Out>, CallbackError>
    where
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Vec<OwnedTerm>) -> R + Send + Sync + 'static,
    {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity_u8 = u8::try_from(arity).map_err(|_| CallbackError::ArityOutOfRange(arity))?;
        let callable: Arc<dyn NativeCallableObj> = Arc::new(SharedFnCallable {
            arity: arity_u8,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid: RawWord::local_pid(0, 1, 0),
            closed: AtomicBool::new(false),
            inner: Arc::clone(inner),
            body: Mutex::new(Some(Arc::new(f))),
            _marker: PhantomData,
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }

    /// Creates an async BEAM-callable Rust closure that executes on the **invoking actor's own
    /// `Pid`**, preserving `self()`, `pdict`, and Cranelift JIT
    /// eligibility across `.await` points and child `CallbackCtx::apply*` calls.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun_async<Args, Out, R, F, Fut>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + Send + 'static,
        F: Fn(CallbackCtx, Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity = Args::STATIC_ARITY.ok_or(CallbackError::ArityNotStatic)?;
        let wrapped: BoxedAsyncCb<Args, Out> = Arc::new(move |ctx, args| {
            let fut = f(ctx, args);
            Box::pin(async move { fut.await.into_callback_result() })
        });
        let callable: Arc<dyn NativeCallableObj> = Arc::new(AsyncFnCallable {
            arity,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid: RawWord::local_pid(0, 1, 0),
            closed: AtomicBool::new(false),
            node: self.clone(),
            body: Mutex::new(Some(wrapped)),
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }

    /// Creates a stateful `FnMut + Send + 'static` BEAM-callable Rust closure (`!Sync` captures
    /// supported). Never holds a `Mutex` while user code runs. A call made while the body is
    /// running, from the same process or another, raises `error:callback_busy` at once rather
    /// than waiting; a call after the body panicked raises `error:callback_poisoned`.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun_mut<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: FnMut(Args) -> R + Send + 'static,
    {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity = Args::STATIC_ARITY.ok_or(CallbackError::ArityNotStatic)?;
        let callable: Arc<dyn NativeCallableObj> = Arc::new(MutFnCallable {
            arity,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid: RawWord::local_pid(0, 1, 0),
            inner: Arc::clone(inner),
            state: Mutex::new(MutCustody::Idle(f)),
            _marker: PhantomData,
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }

    /// Creates a single-shot `FnOnce + Send + 'static` BEAM-callable Rust closure.
    /// Wrong arity raises `badarity` in the dispatcher before the callable is
    /// reached, and argument decode failures raise `badarg` before claiming the
    /// body; once the body is spent, a later call of the right arity raises
    /// `error:callback_consumed` before its arguments are decoded.
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun_once<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: FnOnce(Args) -> R + Send + 'static,
    {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(CallbackError::VmStopped);
        }
        let arity = Args::STATIC_ARITY.ok_or(CallbackError::ArityNotStatic)?;
        let callable: Arc<dyn NativeCallableObj> = Arc::new(OnceFnCallable {
            arity,
            uniq: alloc_uniq128(inner.resources.table_id()),
            creator_pid: RawWord::local_pid(0, 1, 0),
            inner: Arc::clone(inner),
            state: Mutex::new(OnceCustody::Available(f)),
            _marker: PhantomData,
        });
        let cold = inner.resources.alloc_native_callable(Arc::clone(&callable));
        Ok(Fun::from_parts(cold, callable))
    }

    /// Runs `body` on the calling thread with a [`CallbackScope`] whose closures can borrow
    /// local stack variables for `'scope` (`100%` `#![forbid(unsafe_code)]`). On return or
    /// unwind, admission is fenced and active calls drain before borrowed locals go out of
    /// scope; escaped BEAM copies remain valid terms that raise `error:callback_closed`
    /// if called later.
    ///
    /// Each call runs on its own worker thread, admitted by a coordinator thread this
    /// method spawns; the method returns only after that coordinator has joined, so
    /// every admitted call has drained by then. A scoped fun runs one call at a time:
    /// a call made while its previous call is still running raises
    /// `error:callback_busy`.
    pub fn with_callback_scope<'scope, T>(
        &self,
        body: impl FnOnce(&CallbackScope<'scope>) -> T,
    ) -> T {
        let gate = Arc::new(ScopeGate::new());
        let (event_tx, event_rx) = mpsc::channel::<ScopeEvent>();
        let table = Arc::new(ScopeSlotTable::new());
        let scope_handle = CallbackScope {
            node: self.clone(),
            gate: Arc::clone(&gate),
            table: Arc::clone(&table),
            event_tx: event_tx.clone(),
            next_slot: AtomicUsize::new(0),
        };

        std::thread::scope(|s| {
            let table_ref = &*table;
            // The coordinator only admits calls and starts threads, so it is
            // always free for the next event; callbacks and capture
            // destructors run on worker threads.
            let coordinator = s.spawn(move || {
                while let Ok(ev) = event_rx.recv() {
                    match ev {
                        ScopeEvent::Invoke(req) => {
                            if let Err(refused) = table_ref.dispatch(req.slot_idx) {
                                let _ = req.reply_tx.send(refused.into());
                                continue;
                            }
                            let slot_idx = req.slot_idx;
                            // Kept here as well, to answer the call if no thread starts.
                            let pending = Arc::new(Mutex::new(Some(req)));
                            let for_worker = Arc::clone(&pending);
                            let started = std::thread::Builder::new()
                                .name("dream-scoped-callback".to_owned())
                                .spawn_scoped(s, move || {
                                    let taken =
                                        for_worker.lock().unwrap_or_else(|e| e.into_inner()).take();
                                    if let Some(req) = taken {
                                        let rep = table_ref.run_slot(req.slot_idx, &req.arg_slabs);
                                        let _ = req.reply_tx.send(rep);
                                    }
                                });
                            if let Err(err) = started {
                                table_ref.undispatch(slot_idx);
                                let taken =
                                    pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                                if let Some(req) = taken {
                                    let _ = req.reply_tx.send(ScopeReply::Err(
                                        CallbackError::host("thread_spawn", err.to_string()),
                                    ));
                                }
                            }
                        }
                        ScopeEvent::Close(slot_idx) => {
                            // If no thread can start, the closed fun still admits
                            // no calls, and the scope releases its captures on exit.
                            let _ = std::thread::Builder::new()
                                .name("dream-scoped-callback".to_owned())
                                .spawn_scoped(s, move || table_ref.close_slot(slot_idx));
                        }
                        ScopeEvent::Shutdown => break,
                    }
                }
            });

            struct DrainOnDrop<'a, 'sc> {
                gate: &'a ScopeGate,
                event_tx: &'a mpsc::Sender<ScopeEvent>,
                table: &'a ScopeSlotTable<'sc>,
            }
            impl Drop for DrainOnDrop<'_, '_> {
                fn drop(&mut self) {
                    self.gate.fence_and_drain();
                    let _ = self.event_tx.send(ScopeEvent::Shutdown);
                    self.table.clear_all();
                }
            }

            let drain_guard = DrainOnDrop {
                gate: &gate,
                event_tx: &event_tx,
                table: &table,
            };
            let out = body(&scope_handle);
            drop(drain_guard);
            drop(scope_handle);
            let _ = coordinator.join();
            out
        })
    }
}

impl AsyncCtx {
    /// Creates a shared stateless/immutable BEAM-callable Rust closure attributed to this
    /// process's `Pid` (`fun_info(F, pid)`).
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Args) -> R + Send + Sync + 'static,
    {
        self.node().fun_with_creator(self.raw_pid(), f)
    }
}

impl ServiceContext<'_> {
    /// Creates a shared stateless/immutable BEAM-callable Rust closure attributed to this
    /// service's `Pid` (`fun_info(F, pid)`).
    ///
    /// # Errors
    ///
    /// Returns [`CallbackError::VmStopped`] if the VM has stopped, or
    /// [`CallbackError::ArityNotStatic`] when `Args::STATIC_ARITY` is absent
    /// (the built-in tuples carry one; the dynamic `Vec<OwnedTerm>` form and a
    /// custom [`FunArgs`] that chooses `None` do not).
    pub fn fun<Args, Out, R, F>(&self, f: F) -> Result<Fun<Args, Out>, CallbackError>
    where
        Args: FunArgs,
        Out: BeamEncode + Send + 'static,
        R: IntoCallbackReturn<Out> + 'static,
        F: Fn(Args) -> R + Send + Sync + 'static,
    {
        self.node().fun_with_creator(self.raw_pid(), f)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use dreamvm_core_word::AtomTable;

    use super::*;
    use crate::sdk::{Vm, VmConfig};

    /// Runs `f` on its own thread and fails the test when it has not returned
    /// in ten seconds, so a deadlock reports itself instead of hanging.
    fn finishes<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("deadlocked: a capture was dropped while its custody lock was held")
    }

    fn start_vm() -> Vm {
        Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots")
    }

    /// A capture whose destructor re-enters its own fun's control handle, as
    /// any owner of shared state that closes the fun when it goes away would.
    struct ReentrantCapture {
        control: Arc<OnceLock<FunControl>>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for ReentrantCapture {
        fn drop(&mut self) {
            if let Some(control) = self.control.get() {
                control.close();
                let _ = control.is_closed();
            }
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    struct Probe {
        control: Arc<OnceLock<FunControl>>,
        dropped: Arc<AtomicBool>,
    }

    impl Probe {
        fn new() -> Self {
            Self {
                control: Arc::new(OnceLock::new()),
                dropped: Arc::new(AtomicBool::new(false)),
            }
        }

        fn capture(&self) -> ReentrantCapture {
            ReentrantCapture {
                control: Arc::clone(&self.control),
                dropped: Arc::clone(&self.dropped),
            }
        }

        /// Hands the capture its fun's control handle and closes that fun.
        fn close_from<A, O>(&self, fun: &Fun<A, O>) {
            assert!(self.control.set(fun.control()).is_ok());
            let control = fun.control();
            finishes(move || control.close());
            assert!(
                self.dropped.load(Ordering::SeqCst),
                "close must release the capture before it returns"
            );
            assert!(fun.control().is_closed());
        }
    }

    #[test]
    fn closing_a_shared_fun_drops_its_capture_outside_the_body_lock() {
        let vm = start_vm();
        let probe = Probe::new();
        let capture = probe.capture();
        let fun = vm
            .node()
            .fun(move |(): ()| {
                let _keep = &capture;
                0_i64
            })
            .expect("fun");
        probe.close_from(&fun);
    }

    #[test]
    fn closing_an_async_fun_drops_its_capture_outside_the_body_lock() {
        let vm = start_vm();
        let probe = Probe::new();
        let capture = probe.capture();
        let fun = vm
            .node()
            .fun_async(move |_ctx, (): ()| {
                let _keep = &capture;
                async { 0_i64 }
            })
            .expect("fun_async");
        probe.close_from(&fun);
    }

    #[test]
    fn closing_an_idle_mutable_fun_drops_its_capture_outside_the_state_lock() {
        let vm = start_vm();
        let probe = Probe::new();
        let capture = probe.capture();
        let fun = vm
            .node()
            .fun_mut(move |(): ()| {
                let _keep = &capture;
                0_i64
            })
            .expect("fun_mut");
        probe.close_from(&fun);
    }

    #[test]
    fn closing_an_unused_one_shot_fun_drops_its_capture_outside_the_state_lock() {
        let vm = start_vm();
        let probe = Probe::new();
        let capture = probe.capture();
        let fun = vm
            .node()
            .fun_once(move |(): ()| {
                let _keep = &capture;
                0_i64
            })
            .expect("fun_once");
        probe.close_from(&fun);
    }

    #[test]
    fn a_mutable_fun_closed_by_its_own_body_drops_its_capture_outside_the_state_lock() {
        let vm = start_vm();
        let node = vm.node().clone();
        let probe = Probe::new();
        let capture = probe.capture();
        let control = Arc::clone(&probe.control);
        let fun = node
            .fun_mut(move |(): ()| {
                let _keep = &capture;
                // Closing while the body runs retires the capture when the call returns.
                if let Some(control) = control.get() {
                    control.close();
                }
                0_i64
            })
            .expect("fun_mut");
        assert!(probe.control.set(fun.control()).is_ok());

        let callable = Arc::clone(&fun.callable);
        let inner = Arc::clone(&node.core.inner);
        let returned = finishes(move || {
            let mut heap = RegionOwner::with_capacity(64, 8);
            matches!(
                callable.invoke(
                    RawWord::nil(),
                    &[],
                    &mut heap,
                    &inner.atoms,
                    &inner.resources
                ),
                NativeCallableResult::Returned(_)
            )
        });
        assert!(returned, "the running call still returns its value");
        assert!(probe.dropped.load(Ordering::SeqCst));
        assert!(fun.control().is_closed());
    }

    /// A scoped handler whose capture locks the slot table when it drops.
    struct TableCapture {
        table: Arc<OnceLock<Arc<ScopeSlotTable<'static>>>>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for TableCapture {
        fn drop(&mut self) {
            if let Some(table) = self.table.get() {
                drop(table.lock());
            }
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    /// A one-slot table whose handler `body` runs with the table in hand.
    fn table_with_handler(
        body: impl Fn(&ScopeSlotTable<'static>) + Send + 'static,
    ) -> (Arc<ScopeSlotTable<'static>>, Arc<AtomicBool>) {
        let table = Arc::new(ScopeSlotTable::new());
        let cell = Arc::new(OnceLock::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let capture = TableCapture {
            table: Arc::clone(&cell),
            dropped: Arc::clone(&dropped),
        };
        let body_table = Arc::clone(&cell);
        table.register(
            0,
            Box::new(move |_slabs: &[DetachedTermSlab]| {
                let _keep = &capture;
                if let Some(table) = body_table.get() {
                    body(table);
                }
                ScopeReply::Closed
            }),
        );
        assert!(cell.set(Arc::clone(&table)).is_ok());
        (table, dropped)
    }

    /// Breaks the table's own reference cycle once a test is done with it.
    fn forget(table: &ScopeSlotTable<'static>) {
        table.clear_all();
    }

    #[test]
    fn scope_teardown_drops_captured_handlers_outside_the_slot_table_lock() {
        let (table, dropped) = table_with_handler(|_| {});
        let t = Arc::clone(&table);
        finishes(move || t.clear_all());
        assert!(dropped.load(Ordering::SeqCst));
        forget(&table);
    }

    #[test]
    fn closing_an_idle_scoped_slot_drops_its_handler_outside_the_slot_table_lock() {
        let (table, dropped) = table_with_handler(|_| {});
        let t = Arc::clone(&table);
        finishes(move || t.close_slot(0));
        assert!(dropped.load(Ordering::SeqCst));
        forget(&table);
    }

    #[test]
    fn a_scoped_slot_closed_during_its_call_drops_its_handler_outside_the_slot_table_lock() {
        let (table, dropped) = table_with_handler(|table| table.close_slot(0));
        assert!(table.dispatch(0).is_ok());
        let t = Arc::clone(&table);
        let reply = finishes(move || matches!(t.run_slot(0, &[]), ScopeReply::Closed));
        assert!(reply);
        assert!(dropped.load(Ordering::SeqCst));
        forget(&table);
    }

    #[test]
    fn scope_gate_fence_waits_for_every_admitted_call_and_refuses_later_ones() {
        let gate = Arc::new(ScopeGate::new());
        assert!(gate.try_enter());
        let draining = Arc::clone(&gate);
        let drain = std::thread::spawn(move || draining.fence_and_drain());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !gate.is_closed() {
            assert!(std::time::Instant::now() < deadline, "fence never closed");
            std::thread::yield_now();
        }
        assert!(!gate.try_enter(), "admission after the fence");
        assert!(!drain.is_finished(), "drain returned with a call admitted");
        gate.leave();
        drain.join().expect("drain thread");
        assert!(!gate.try_enter());
    }

    #[test]
    fn scope_gate_admits_nothing_that_the_drain_has_not_waited_for() {
        for _ in 0..200 {
            let gate = Arc::new(ScopeGate::new());
            let active = Arc::new(AtomicUsize::new(0));
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    let gate = Arc::clone(&gate);
                    let active = Arc::clone(&active);
                    std::thread::spawn(move || {
                        while gate.try_enter() {
                            active.fetch_add(1, Ordering::SeqCst);
                            std::thread::yield_now();
                            active.fetch_sub(1, Ordering::SeqCst);
                            gate.leave();
                        }
                    })
                })
                .collect();
            std::thread::yield_now();
            gate.fence_and_drain();
            assert_eq!(
                active.load(Ordering::SeqCst),
                0,
                "a call was running when the drain returned"
            );
            for worker in workers {
                worker.join().expect("worker");
            }
        }
    }

    /// A value the codec cannot write.
    struct Unencodable;

    impl BeamEncode for Unencodable {
        fn encode_beam<S: TermSink>(&self, _sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            Err(CoreEncodeError::SystemLimit)
        }
    }

    #[test]
    fn a_scoped_fun_whose_result_cannot_be_encoded_reports_system_limit_not_badarg() {
        let vm = start_vm();
        vm.node().with_callback_scope(|scope| {
            let unencodable = scope.fun(|(): ()| Unencodable).expect("fun");
            let wants_one_arg = scope.fun(|(x,): (i64,)| x).expect("fun");
            let table = &scope.table;
            assert!(table.dispatch(0).is_ok());
            assert!(
                matches!(table.run_slot(0, &[]), ScopeReply::SystemLimit),
                "an output encoding failure is system_limit"
            );
            // The input side keeps `badarg`.
            assert!(table.dispatch(1).is_ok());
            assert!(matches!(
                table.run_slot(1, &[]),
                ScopeReply::Err(CallbackError::BadArg)
            ));
            drop((unencodable, wants_one_arg));
        });
    }

    #[test]
    fn an_argument_type_without_a_static_arity_is_not_reported_as_an_out_of_range_arity() {
        let vm = start_vm();
        let node = vm.node();
        let not_static = |what: &str, err: Option<CallbackError>| {
            let err = err.unwrap_or_else(|| panic!("{what} must refuse a dynamic argument type"));
            assert!(
                matches!(err, CallbackError::ArityNotStatic),
                "{what}: {err:?}"
            );
            let message = err.to_string();
            assert!(!message.contains("exceeds"), "{what}: {message}");
            // Scoped callers cannot use `Node::fun_arity`, so a tuple comes first.
            assert!(
                message.contains("(A,)") && message.contains("Node::fun_arity"),
                "{what}: {message}"
            );
        };
        not_static("fun", node.fun(|_: Vec<OwnedTerm>| 0_i64).err());
        not_static("fun_mut", node.fun_mut(|_: Vec<OwnedTerm>| 0_i64).err());
        not_static("fun_once", node.fun_once(|_: Vec<OwnedTerm>| 0_i64).err());
        not_static(
            "fun_async",
            node.fun_async(|_ctx, _: Vec<OwnedTerm>| async { 0_i64 })
                .err(),
        );
        node.with_callback_scope(|scope| {
            not_static("scope.fun", scope.fun(|_: Vec<OwnedTerm>| 0_i64).err());
        });

        // A known arity beyond BEAM's limit is the out-of-range case.
        let too_big = node
            .fun_arity(256, |_| 0_i64)
            .expect_err("256 arguments are refused");
        assert!(matches!(too_big, CallbackError::ArityOutOfRange(256)));
        assert!(node.fun_arity(255, |_| 0_i64).is_ok());
    }

    #[test]
    fn an_exception_whose_reason_cannot_be_encoded_raises_system_limit_with_class_error() {
        let atoms = AtomTable::new();
        let system_limit = atoms.intern("system_limit");
        for class_atom in [ATOM_ERROR, ATOM_EXIT, ATOM_THROW] {
            let raised =
                raised_or_system_limit(class_atom, Err(CoreEncodeError::SystemLimit), &atoms);
            let NativeCallableResult::Raised { class_atom, reason } = raised else {
                panic!("an unencodable reason still raises");
            };
            assert_eq!(
                class_atom, ATOM_ERROR,
                "a lost reason cannot keep its class"
            );
            assert_eq!(reason, RawWord::atom(system_limit));
        }
        let reason = RawWord::small(7);
        let kept = raised_or_system_limit(ATOM_THROW, Ok(reason), &atoms);
        assert!(matches!(
            kept,
            NativeCallableResult::Raised { class_atom, reason: r }
                if class_atom == ATOM_THROW && r == reason
        ));
    }

    #[test]
    fn a_callback_error_raises_its_chosen_class_and_reason() {
        let vm = start_vm();
        let node = vm.node();
        let mut heap = RegionOwner::with_capacity(64, 8);
        let err = CallbackError::Raise {
            class: ExceptionClass::Throw,
            reason: OwnedTerm::from_atom(Atom::known("nope")),
        };
        let NativeCallableResult::Raised { class_atom, reason } =
            err.into_callable_result(&mut heap, &node.core.inner)
        else {
            panic!("a raise raises");
        };
        assert_eq!(class_atom, ATOM_THROW);
        assert_eq!(reason, RawWord::atom(node.core.inner.atoms.intern("nope")));
    }
}
