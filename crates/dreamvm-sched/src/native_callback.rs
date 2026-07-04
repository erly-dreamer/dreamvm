//! The native-callback-into-BEAM handle: a native Rust operation applies an
//! Erlang fun/MFA mid-flight and resumes with the result.
//!
//! # The primitive
//!
//! Several v0.7 OTP-parity gaps converge on one need: a Rust *native* operation
//! -- a rustls TLS hook (`sni_fun` / `verify_fun`), the distribution coordinator
//! (a custom `epmd_module:register_node/3` + `port_please/2`), a socket
//! `select`/`nowait` resolver, a custom `erl_tracer` module -- must, in the
//! middle of the native operation, apply an Erlang fun/MFA and use its result.
//! The applied code is arbitrary loaded bytecode: it cannot be special-cased in
//! Rust and it must run on the VM, on a scheduled process, under `catch`.
//!
//! This handle is the thin native-facing layer over the existing VM-apply
//! trampoline that already backs the KA-3 native file device (`HostOp::ApplyMfa`
//! -> transient applier -> result route). It reuses that transient-applier
//! machinery verbatim; the ONLY new seam is the result *sink*: instead of a
//! device pid's mailbox, the outcome is ETF-encoded and delivered down a
//! [`tokio::sync::oneshot`] channel the native caller awaits.
//!
//! # Contract
//!
//! - [`NativeCallbackHandle::request`] queues the apply and returns the
//!   receiver immediately; the caller `await`s it (or, in a synchronous test,
//!   pumps the scheduler and `try_recv`s). [`NativeCallbackHandle::apply`] is
//!   the `async` convenience over that.
//! - The outcome mirrors OTP `catch module:function(args)`: the return value on
//!   a normal return, or `{'EXIT', Reason}` on a raise. An unresolvable target
//!   yields `{'EXIT', undef}`.
//! - The caller `await`s OFF the scheduler thread (on its own tokio task), so no
//!   scheduler thread ever blocks -- the resilience discipline (ADR 0012
//!   amendment, `docs/stewardship/resilience.md`): never `block_on` a scheduler
//!   thread; genuine async awaits a future.
//! - The applier is a real scheduled process: unlike the file device's pure
//!   tokenizer it may send/receive/spawn and run across many slots. The route
//!   fires on its exit regardless, so blocking applied code is supported
//!   (the native caller's `await` simply spans those slots).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender as MpscSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::{EtfError, etf_to_dream};
use dreamvm_node_substrate::HostOp;
use erly_symbols::Atom;
use tokio::sync::oneshot;

use crate::io::NativeApplyPending;

/// Why a native callback could not be dispatched or completed.
#[derive(Debug)]
pub enum NativeCallbackError {
    /// An argument term could not be converted into a VM term.
    ArgConversion(EtfError),
    /// The scheduler's `HostOp` channel is closed (the scheduler is gone).
    SchedulerGone,
    /// The apply was dispatched but the result channel closed before a value
    /// arrived: the applier produced an unencodable outcome, or the scheduler
    /// shut down mid-apply.
    Cancelled,
}

impl std::fmt::Display for NativeCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ArgConversion(e) => write!(f, "native callback arg conversion failed: {e}"),
            Self::SchedulerGone => write!(f, "native callback scheduler channel closed"),
            Self::Cancelled => write!(f, "native callback result channel closed before a value"),
        }
    }
}

impl std::error::Error for NativeCallbackError {}

/// A cloneable, `Send` handle a native operation uses to apply an Erlang
/// fun/MFA on the VM and await the result. Obtain one from
/// [`Scheduler::native_callback_handle`](crate::Scheduler::native_callback_handle).
#[derive(Clone)]
pub struct NativeCallbackHandle {
    host_op_tx: MpscSender<HostOp>,
    pending: NativeApplyPending,
    atom_table: Arc<AtomTable>,
    next_token: Arc<AtomicU64>,
}

impl NativeCallbackHandle {
    /// Build a handle from the scheduler's native-callback wiring. Called by
    /// [`Scheduler::native_callback_handle`](crate::Scheduler::native_callback_handle);
    /// not constructed directly by consumers.
    pub(crate) fn new(
        host_op_tx: MpscSender<HostOp>,
        pending: NativeApplyPending,
        atom_table: Arc<AtomTable>,
    ) -> Self {
        Self {
            host_op_tx,
            pending,
            atom_table,
            next_token: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Queue `catch module:function(args)` on the VM and return the receiver the
    /// outcome will be sent down. Non-blocking; does no VM work itself.
    ///
    /// `args` are ETF terms (the `Send`-safe currency the native sites and the
    /// wire already speak); they are converted to VM terms here, next to the
    /// caller, exactly as the KA-3 file host converts `request_apply` args.
    pub fn request(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<erly_etf::Term>,
    ) -> Result<oneshot::Receiver<erly_etf::Term>, NativeCallbackError> {
        let dream_args = args
            .iter()
            .map(|a| etf_to_dream(a, &self.atom_table))
            .collect::<Result<Vec<_>, _>>()
            .map_err(NativeCallbackError::ArgConversion)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender BEFORE pushing the op: the drain pops it back out by
        // token (a one-shot sender cannot ride the `Clone + Eq` `HostOp` wire).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, reply_tx);

        self.host_op_tx
            .send(HostOp::ApplyMfaNative {
                token,
                module,
                function,
                args: dream_args,
            })
            .map_err(|_| {
                // Scheduler gone: reclaim the deposited sender so it does not leak.
                self.pending
                    .lock()
                    .expect("native-apply registry poisoned")
                    .remove(&token);
                NativeCallbackError::SchedulerGone
            })?;

        Ok(reply_rx)
    }

    /// Apply `catch module:function(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request`]. Awaits off the scheduler
    /// thread on the caller's own task.
    pub async fn apply(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<erly_etf::Term>,
    ) -> Result<erly_etf::Term, NativeCallbackError> {
        let rx = self.request(module, function, args)?;
        rx.await.map_err(|_| NativeCallbackError::Cancelled)
    }

    /// Queue `catch Fun(args)` on the VM and return the receiver the outcome will
    /// be sent down. Non-blocking; does no VM work itself.
    ///
    /// The fun sibling of [`Self::request`]: the target is a CLOSURE VALUE, not
    /// an `M:F`. This is the path the fun-valued consumers need -- a TLS
    /// `sni_fun` / `verify_fun` is `fun((...)) -> ...`, not a module/function
    /// pair. `fun` and `args` are ETF terms (the `Send`-safe currency the native
    /// sites speak; a consumer holding a live DREAM closure encodes it with
    /// `dream_to_etf` first). They are converted to VM terms here; the fun
    /// decodes to a wire-decoded `NEW_FUN_EXT` closure that the drain resolves to
    /// its loaded lambda before entering it -- the same fixup the interpreter's
    /// own `binary_to_term`-sourced `apply/2` uses.
    pub fn request_fun(
        &self,
        fun: erly_etf::Term,
        args: Vec<erly_etf::Term>,
    ) -> Result<oneshot::Receiver<erly_etf::Term>, NativeCallbackError> {
        let dream_fun =
            etf_to_dream(&fun, &self.atom_table).map_err(NativeCallbackError::ArgConversion)?;
        let dream_args = args
            .iter()
            .map(|a| etf_to_dream(a, &self.atom_table))
            .collect::<Result<Vec<_>, _>>()
            .map_err(NativeCallbackError::ArgConversion)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender BEFORE pushing the op (see [`Self::request`]).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, reply_tx);

        self.host_op_tx
            .send(HostOp::ApplyFunNative {
                token,
                fun: dream_fun,
                args: dream_args,
            })
            .map_err(|_| {
                self.pending
                    .lock()
                    .expect("native-apply registry poisoned")
                    .remove(&token);
                NativeCallbackError::SchedulerGone
            })?;

        Ok(reply_rx)
    }

    /// Apply `catch Fun(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request_fun`]. Awaits off the
    /// scheduler thread on the caller's own task.
    pub async fn apply_fun(
        &self,
        fun: erly_etf::Term,
        args: Vec<erly_etf::Term>,
    ) -> Result<erly_etf::Term, NativeCallbackError> {
        let rx = self.request_fun(fun, args)?;
        rx.await.map_err(|_| NativeCallbackError::Cancelled)
    }
}
