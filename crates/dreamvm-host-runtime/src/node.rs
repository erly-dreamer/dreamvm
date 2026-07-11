//! The `Node` handle: an off-VM caller's typed door into a running DREAM VM
//! (v0.8 C3).
//!
//! A `Node` is the ergonomic, typed surface over the raw
//! [`EvalHandle`](dreamvm_node_substrate::EvalHandle): where the handle deals in
//! bare VM `Term`s and channel aliases, `Node` deals in Rust values through the
//! codec ([`Encode`] args in, [`Decode`] result out) and owns the timeout +
//! cancel dance. It is cheap to clone (an `Arc`-backed handle inside) and `Send`,
//! so a whole application's worth of tokio tasks / OS threads share one.
//!
//! # This increment: the `eval` half
//!
//! `Node::eval` runs `M:F(Args)` on a fresh, crash-isolated, BEAM-visible
//! transient runner and decodes its result -- the default import primitive
//! (`06-imports.md` rung 0). Two tiers:
//!
//! - [`Node::eval`] -- `async`: awaits ingress capacity (backpressure), then
//!   awaits the reply under a caller-supplied timeout, cancelling (and killing
//!   the runner) on expiry.
//! - [`Node::eval_blocking`] -- the thread-tier idiom: a plain blocking receive
//!   on the reply, for an OS thread that can afford to park until the answer
//!   (or the VM) arrives.
//!
//! The `send` / `call` / `spawn_gen_server` surface and the `{global,_}` /
//! `{via,_,_}` resolver ride a follow-on increment (see the crate scope doc):
//! `call`'s local channel-alias reply route needs a server-side reply-routing
//! change first (`reply_gen_call` shortcuts a LOCAL caller's alias-form reply to
//! the caller pid rather than routing it through the alias).

use std::time::Duration;

use dreamvm_nif::{Decode, Encode, TermRef, encode_to_term};
use dreamvm_node_substrate::{EvalDispatchError, EvalHandle};
use dreamvm_process::CompletionSender;
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use erly_symbols::Atom;

/// Why an [`Node::eval`] did not produce a decoded value.
#[derive(Debug)]
pub enum EvalError {
    /// The eval could not be queued onto the VM's ingress lane (the VM is gone,
    /// or the non-blocking path found the bounded lane full).
    Dispatch(EvalDispatchError),
    /// The caller-supplied timeout elapsed before a reply arrived. The runner
    /// has been cancelled (killed).
    Timeout,
    /// The MFA raised: the runner's outcome was `{'EXIT', Reason}` (OTP `catch`
    /// semantics). `reason` is the rendered reason term. (A function that
    /// legitimately RETURNS `{'EXIT', _}` is indistinguishable from a crash --
    /// exactly OTP's `catch` ambiguity.)
    Crashed {
        /// The rendered `Reason` of the `{'EXIT', Reason}` outcome.
        reason: String,
    },
    /// The reply arrived but did not decode into the requested Rust type.
    Decode(String),
    /// The reply channel closed with no value: the VM shut down mid-eval, or the
    /// eval was cancelled from elsewhere.
    Closed,
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(e) => write!(f, "eval dispatch failed: {e}"),
            Self::Timeout => write!(f, "eval timed out (runner cancelled)"),
            Self::Crashed { reason } => write!(f, "eval crashed: {reason}"),
            Self::Decode(msg) => write!(f, "eval reply decode failed: {msg}"),
            Self::Closed => write!(f, "eval reply channel closed with no value"),
        }
    }
}

impl std::error::Error for EvalError {}

/// A cloneable, `Send` handle into a running DREAM VM for off-VM callers.
#[derive(Clone)]
pub struct Node {
    eval: EvalHandle,
}

impl Node {
    /// Wrap a scheduler's [`EvalHandle`] as a typed `Node`. The persistent
    /// headless boot (and any embedder) builds this from
    /// `Scheduler::eval_handle`.
    pub fn new(eval: EvalHandle) -> Self {
        Self { eval }
    }

    /// Run `module:function(args)` on a fresh crash-isolated runner and decode
    /// the result as `T`, awaiting the reply for at most `timeout`.
    ///
    /// Backpressure-aware: awaits ingress capacity before the eval is queued. On
    /// timeout the runner is cancelled (killed) and [`EvalError::Timeout`] is
    /// returned; a raise surfaces as [`EvalError::Crashed`].
    pub async fn eval<T: Decode, A: Encode>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        let alias = self.eval.mint_alias();
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .request(
                alias.clone(),
                sender,
                mfa_atom(module),
                mfa_atom(function),
                encode_args(args),
            )
            .await
            .map_err(EvalError::Dispatch)?;

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => decode_reply::<T>(&reply),
            Ok(Err(_closed)) => Err(EvalError::Closed),
            Err(_elapsed) => {
                // The caller owns the timeout: unregister the alias and kill the
                // runner so an abandoned eval does not run forever.
                self.eval.cancel(alias).await;
                Err(EvalError::Timeout)
            }
        }
    }

    /// The thread-tier twin of [`Self::eval`]: queue the eval and BLOCK the
    /// calling thread until the reply arrives (or the VM / eval channel closes).
    ///
    /// No timeout -- an OS thread that called the blocking API is stating it can
    /// park until the answer arrives; a hung MFA blocks it (use [`Self::eval`]
    /// with a timeout if that is not acceptable). Must run OFF any tokio worker
    /// (it blocks); calling it inside an async context panics, exactly like
    /// every other `blocking_*`.
    pub fn eval_blocking<T: Decode, A: Encode>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<T, EvalError> {
        let alias = self.eval.mint_alias();
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .try_request(
                alias,
                sender,
                mfa_atom(module),
                mfa_atom(function),
                encode_args(args),
            )
            .map_err(EvalError::Dispatch)?;

        match rx.blocking_recv() {
            Ok(reply) => decode_reply::<T>(&reply),
            Err(_closed) => Err(EvalError::Closed),
        }
    }
}

/// Intern an MFA atom. `Atom` interning is content-addressed and needs no VM
/// atom table, so this is safe off any thread.
fn mfa_atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid MFA atom")
}

/// Encode each arg through the codec and DETACH it off-heap, so the resulting
/// terms are heap-independent and safe to hand to the scheduler thread under the
/// arena flip (the boundary-detach discipline; a no-op-shaped clone under the
/// default build).
fn encode_args<A: Encode>(args: &[A]) -> Vec<Term> {
    args.iter()
        .map(|a| OffHeapTerm::detach(&encode_to_term(a)).into_term())
        .collect()
}

/// Decode a `{Ref, Outcome}` eval reply into `T`, mapping the `{'EXIT', Reason}`
/// crash shape to [`EvalError::Crashed`].
fn decode_reply<T: Decode>(reply: &Term) -> Result<T, EvalError> {
    let outcome = match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        other => {
            return Err(EvalError::Decode(format!(
                "eval reply was not {{Ref, Outcome}}: {other:?}"
            )));
        }
    };
    if let Some(reason) = exit_reason(&outcome) {
        return Err(EvalError::Crashed { reason });
    }
    T::decode(TermRef::new(&outcome)).map_err(|e| EvalError::Decode(e.to_string()))
}

/// If `outcome` is the OTP-`catch` crash shape `{'EXIT', Reason}`, render
/// `Reason`; otherwise `None`.
fn exit_reason(outcome: &Term) -> Option<String> {
    let ReprView::Tuple(elems) = outcome.view() else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    match elems[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "EXIT" => Some(format!("{:?}", elems[1])),
        _ => None,
    }
}
