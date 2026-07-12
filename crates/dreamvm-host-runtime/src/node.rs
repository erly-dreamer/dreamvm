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
//! # The surface
//!
//! - [`Node::eval`] / [`Node::eval_blocking`] -- run `M:F(Args)` on a fresh,
//!   crash-isolated, BEAM-visible transient runner and decode the result (the
//!   default import primitive, `06-imports.md` rung 0). Async awaits ingress
//!   capacity then the reply under a caller timeout (cancelling + killing the
//!   runner on expiry); the blocking twin is the thread-tier idiom.
//! - [`Node::call`] / [`Node::call_blocking`] -- `gen_call` an EXISTING process
//!   over the OTP 24+ alias-form envelope, the reply routing back through the
//!   channel alias (the `reply_gen_call` local-alias route).
//! - [`Node::send`] -- fire-and-forget `!` (a gen_server sees it as
//!   `handle_info`). The async `call`/`send` resolve a `{global, Name}` /
//!   `{via, Mod, Name}` dest to a pid via `Mod:whereis_name` eval; the blocking
//!   `call_blocking` cannot await that eval, so those dests stay a typed
//!   `UnresolvedDest` there.
//! - [`Node::spawn_gen_server`] -- launch a native gen_server on the VM over the
//!   C1 child-spawn seam and get its pid (blocking; the drive task rides the
//!   VM's own runtime).

use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;
use std::time::Duration;

use dreamvm_messaging::{Dest, DestError, IntoDest, ReplyHost, Request};
use dreamvm_nif::imports::{BeamImportRegistration, ImportHost, ImportInfraError};
use dreamvm_nif::{
    ConvError, Decode, Encode, OwnedTerm, TermRef, encode_owned_to_term, encode_to_term,
};
use dreamvm_node_substrate::{EvalDispatchError, EvalHandle, SendDest};
use dreamvm_process::CompletionSender;
use dreamvm_sched::{ChildSpawnError, Scheduler, SpawnChildFactory, SpawnChildRequest};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{GenServer, GenServerError};
use erly_symbols::{Atom, Pid, Ref};

use crate::process_tier::{
    AckLatch, InitAck, ProcessSpec, SpecKind, ThreadTierPool, async_spawn_factory,
    sync_spawn_factory, thread_spawn_factory,
};
use crate::spawn_gen_server;
use crate::typed_gen_server::TypedGenServer;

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
    Decode(ConvError),
    /// The VM reply did not have the protocol shape required by the operation.
    InvalidReply(String),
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
            Self::Decode(error) => write!(f, "eval reply decode failed: {error}"),
            Self::InvalidReply(detail) => write!(f, "invalid eval reply: {detail}"),
            Self::Closed => write!(f, "eval reply channel closed with no value"),
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dispatch(error) => Some(error),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// A cloneable, `Send` handle into a running DREAM VM for off-VM callers.
#[derive(Clone)]
pub struct Node {
    eval: EvalHandle,
    spawn_child: StdSender<SpawnChildRequest>,
    thread_pool: Arc<ThreadTierPool>,
}

impl Node {
    /// Wrap a scheduler's [`EvalHandle`] + child-spawn sender as a typed `Node`,
    /// sharing `thread_pool` (the bounded thread-tier ceiling) across every
    /// clone. The persistent headless boot (and any embedder) builds this from
    /// `Scheduler::eval_handle` + `Scheduler::spawn_child_sender` + a
    /// [`ThreadTierPool`](crate::ThreadTierPool).
    pub fn new(
        eval: EvalHandle,
        spawn_child: StdSender<SpawnChildRequest>,
        thread_pool: Arc<ThreadTierPool>,
    ) -> Self {
        Self {
            eval,
            spawn_child,
            thread_pool,
        }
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
        let outcome = self
            .eval_outcome(module, function, encode_args(args), timeout)
            .await?;
        T::decode(TermRef::new(&outcome)).map_err(EvalError::Decode)
    }

    /// The eval flow returning the raw OUTCOME term (not decoded): mint alias,
    /// request, await under `timeout`, and unwrap `{Ref, Outcome}` (mapping the
    /// `{'EXIT', Reason}` crash shape to [`EvalError::Crashed`]). Backs both
    /// [`Self::eval`] (which then decodes) and the `{global,_}`/`{via,_,_}`
    /// resolver (which inspects the outcome for a pid). Args are pre-built terms.
    async fn eval_outcome(
        &self,
        module: &str,
        function: &str,
        args: Vec<Term>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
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
                args,
            )
            .await
            .map_err(EvalError::Dispatch)?;

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => outcome_of(&reply),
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

    /// Evaluate an MFA with heterogeneous owned term arguments.
    ///
    /// This is the owned-term twin of [`Self::eval_blocking`]. The generic
    /// method is preferable when all arguments share a Rust type; use this
    /// form when one call needs already-built terms of different shapes, such
    /// as an abstract-forms list and a compiler options list.
    ///
    /// The arguments and result are detached [`OwnedTerm`] values, never bare
    /// VM term words. Crash classification and blocking behavior match
    /// [`Self::eval_blocking`].
    pub fn eval_blocking_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, EvalError> {
        let args = args.into_iter().map(OwnedTerm::into_raw).collect();
        self.eval_blocking_detached_terms(module, function, args)
            .map(|term| OwnedTerm::from_raw(&term))
    }

    /// Raw-term implementation for [`Self::compile_and_load`] and
    /// [`Self::eval_blocking_terms`].
    fn eval_blocking_raw_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, EvalError> {
        let detached: Vec<Term> = args
            .iter()
            .map(|t| OffHeapTerm::detach(t).into_term())
            .collect();
        self.eval_blocking_detached_terms(module, function, detached)
    }

    /// Execute a blocking eval after the arguments have crossed the ownership
    /// boundary. The public owned-term path can hand its storage over directly;
    /// raw internal callers detach before reaching this seam.
    fn eval_blocking_detached_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, EvalError> {
        let alias = self.eval.mint_alias();
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .try_request(alias, sender, mfa_atom(module), mfa_atom(function), args)
            .map_err(EvalError::Dispatch)?;
        match rx.blocking_recv() {
            Ok(reply) => outcome_of(&reply),
            Err(_closed) => Err(EvalError::Closed),
        }
    }

    /// Compile Erlang SOURCE into this running VM and load it, returning the
    /// module name. No file, no `erlc`, no toolchain on the machine: DREAM
    /// hosts the OTP compiler, so every step here is OTP code that DREAM is
    /// executing.
    ///
    /// The pipeline is `erl_scan:string/1` -> `erl_parse:parse_form/1` per
    /// form -> `compile:forms/2` -> `erlang:load_module/2`. The module is live
    /// the moment this returns: call it with [`Self::eval_blocking`], let BEAM
    /// code call it, or let it call back into a native Rust process. It needs a
    /// code path that reaches the `compiler` and `stdlib` applications (see
    /// `DreamConfig::erl_libs` for an embedded VM).
    ///
    /// BLOCKS the calling thread (it is a series of evals), so the
    /// [`Self::eval_blocking`] rule applies: must run OFF any tokio worker.
    ///
    /// NOT a substitute for `erlc` in a build. This compiles through
    /// `compile:forms/2`, which sees no `epp` file context: no `-include`
    /// resolution against the filesystem, and no source-named chunks in the
    /// image. It is for source you have in hand, at runtime.
    pub fn compile_and_load(&self, src: &str) -> Result<String, EvalError> {
        fn decode_err(what: &str, got: &Term) -> EvalError {
            EvalError::InvalidReply(format!("{what}: unexpected {got:?}"))
        }
        fn erl_list(items: Vec<Term>) -> Term {
            items
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, t| Term::cons(t, acc))
        }
        fn elem(t: &Term, tag: &str, idx: usize, what: &str) -> Result<Term, EvalError> {
            t.as_tuple()
                .filter(|e| e.first().is_some_and(|h| is_atom(h, tag)))
                .and_then(|e| e.get(idx).cloned())
                .ok_or_else(|| decode_err(what, t))
        }

        // `erl_scan:string/1` takes an Erlang STRING (a list of codepoints),
        // NOT a binary.
        let chars = erl_list(src.chars().map(|c| Term::int(c as i64)).collect());
        let scanned = self.eval_blocking_raw_terms("erl_scan", "string", vec![chars])?;
        let tokens = elem(&scanned, "ok", 1, "erl_scan:string/1")?;

        // A form is `dot`-terminated: split the token list on `dot`, parse each
        // chunk into an abstract form.
        let mut forms = Vec::new();
        let mut chunk = Vec::new();
        for token in cons_iter(&tokens) {
            let is_dot = token
                .as_tuple()
                .and_then(|e| e.first().cloned())
                .is_some_and(|h| is_atom(&h, "dot"));
            chunk.push(token);
            if is_dot {
                let form_tokens = erl_list(std::mem::take(&mut chunk));
                let parsed =
                    self.eval_blocking_raw_terms("erl_parse", "parse_form", vec![form_tokens])?;
                forms.push(elem(&parsed, "ok", 1, "erl_parse:parse_form/1")?);
            }
        }

        let opts = erl_list(vec![
            Term::atom(mfa_atom("binary")),
            Term::atom(mfa_atom("return_errors")),
        ]);
        let compiled =
            self.eval_blocking_raw_terms("compile", "forms", vec![erl_list(forms), opts])?;

        // `{ok, Module, Beam}`, or `{error, Errors, Warnings}` carrying the
        // compiler's own diagnostics -- far more use than a flattened string,
        // so surface them rather than swallowing them.
        let module = elem(&compiled, "ok", 1, "compile:forms/2").map_err(|_| {
            EvalError::InvalidReply(format!("compile:forms/2 failed: {compiled:?}"))
        })?;
        let beam = elem(&compiled, "ok", 2, "compile:forms/2")?;
        let name = match module.view() {
            dreamvm_term::ReprView::Atom(a) => a.atom().as_str().to_string(),
            _ => return Err(decode_err("compile:forms/2 module name", &module)),
        };

        // `erlang:load_module/2` is OTP BYTECODE, not a BIF, and it guards its
        // prepared-code handle on `is_reference/1` (erlang.erl:7513, per
        // `-opaque prepared_code() :: reference()` at erlang.erl:394).
        let loaded = self.eval_blocking_raw_terms("erlang", "load_module", vec![module, beam])?;
        elem(&loaded, "module", 1, "erlang:load_module/2").map_err(|_| {
            EvalError::InvalidReply(format!("erlang:load_module/2 failed: {loaded:?}"))
        })?;
        Ok(name)
    }

    /// Blocking eval returning the RAW outcome term (the [`ImportHost`] seam,
    /// v0.8 C4). Mirrors [`Self::eval_blocking`] but hands back the outcome
    /// undecoded AND unclassified -- crash shapes included -- so the import
    /// boundary can classify `undef` STRUCTURALLY from the reason term rather
    /// than from a rendered string. `args` are already-built (and detached)
    /// terms.
    fn eval_blocking_raw(
        &self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, EvalError> {
        let alias = self.eval.mint_alias();
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .try_request(alias, sender, mfa_atom(module), mfa_atom(function), args)
            .map_err(EvalError::Dispatch)?;
        match rx.blocking_recv() {
            Ok(reply) => unwrap_reply(&reply),
            Err(_closed) => Err(EvalError::Closed),
        }
    }

    /// `gen_call` an EXISTING process and decode its reply, awaiting for at most
    /// `timeout` (v0.8 C3, the direct-wire `Node::call`).
    ///
    /// Builds the OTP 24+ alias-form envelope `{'$gen_call', {From, [alias |
    /// Ref]}, Req}` and sends it to the resolved server; the reply routes back
    /// through the channel alias (the `reply_gen_call` local-alias route). On
    /// timeout the alias is unregistered (a late reply then drops) and
    /// [`CallError::Timeout`] returned. `{global, _}` / `{via, _, _}` dests are
    /// not yet resolved off-VM (a follow-on resolver); they return
    /// [`CallError::UnresolvedDest`].
    pub async fn call<R: Request>(
        &self,
        to: impl IntoDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        let dest = self
            .resolve_dest(to.into_dest(), timeout)
            .await
            .map_err(CallError::Resolve)?;
        let alias = self.eval.mint_alias();
        let envelope = build_gen_call_envelope(self.eval.caller(), &alias, req);
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .request_call(alias.clone(), sender, dest, envelope)
            .await
            .map_err(CallError::Dispatch)?;

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => decode_call_reply::<R::Reply>(&reply),
            Ok(Err(_closed)) => Err(CallError::Closed),
            Err(_elapsed) => {
                self.eval.cancel(alias).await;
                Err(CallError::Timeout)
            }
        }
    }

    /// The thread-tier twin of [`Self::call`]: block the calling thread until the
    /// reply arrives (or the VM / reply channel closes). No timeout -- see
    /// [`Self::eval_blocking`]. Must run OFF any tokio worker.
    pub fn call_blocking<R: Request>(
        &self,
        to: impl IntoDest,
        req: R,
    ) -> Result<R::Reply, CallError> {
        let dest = dest_to_send_dest(to.into_dest(), self.eval.node())
            .map_err(CallError::UnresolvedDest)?;
        let alias = self.eval.mint_alias();
        let envelope = build_gen_call_envelope(self.eval.caller(), &alias, req);
        let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
        let sender = CompletionSender::new(move |term| {
            let _ = tx.send(term);
        });
        self.eval
            .try_request_call(alias, sender, dest, envelope)
            .map_err(CallError::Dispatch)?;

        match rx.blocking_recv() {
            Ok(reply) => decode_call_reply::<R::Reply>(&reply),
            Err(_closed) => Err(CallError::Closed),
        }
    }

    /// `gen_server:multi_call` (v0.8 C7): send the same `req` to every dest,
    /// gather the replies under a SINGLE shared deadline, and return
    /// `(replies, failed)` -- `(Vec<(Dest, R::Reply)>, Vec<Dest>)`.
    ///
    /// Each dest is called through the ordinary [`Self::call`] machinery (its
    /// own alias + reply route), and the calls are awaited concurrently against
    /// one `timeout`-derived deadline rather than N independent ones -- so a slow
    /// server does not extend the wall time past `timeout`. A dest that does not
    /// reply in time, or whose call errors (dispatch / decode / unresolved),
    /// lands in `failed`; the OTP `multi_call` shape where `BadNodes` are the
    /// non-repliers. No new scheduler state -- pure scatter/gather over `call`.
    ///
    /// `req` is cloned once per dest, so `R: Clone`.
    pub async fn multi_call<R: Request + Clone>(
        &self,
        dests: Vec<Dest>,
        req: R,
        timeout: Duration,
    ) -> (Vec<(Dest, R::Reply)>, Vec<Dest>) {
        let deadline = tokio::time::Instant::now() + timeout;
        let calls = dests.into_iter().map(|dest| {
            let req = req.clone();
            async move {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let result = self.call(dest.clone(), req, remaining).await;
                (dest, result)
            }
        });

        let mut replies = Vec::new();
        let mut failed = Vec::new();
        for (dest, result) in futures_util::future::join_all(calls).await {
            match result {
                Ok(reply) => replies.push((dest, reply)),
                Err(_) => failed.push(dest),
            }
        }
        (replies, failed)
    }

    /// The thread-tier twin of [`Self::multi_call`]: scatter the same `req` to
    /// every dest and gather the replies from the calling thread, bounded by a
    /// single shared `timeout`. Must run OFF any tokio worker (like
    /// [`Self::call_blocking`]).
    ///
    /// Runtime-free, mirroring `call_blocking`: it issues each request through
    /// the non-blocking ingress lane, then polls the reply channels against one
    /// deadline (the VM drives each reply from its own thread). A dest that does
    /// not reply by the deadline, whose call errors, or that needs the off-VM
    /// resolver (`{global,_}`/`{via,_,_}`) lands in `failed`; dropping its
    /// receiver drops any late reply, exactly as [`Self::call`]'s alias cancel.
    pub fn multi_call_blocking<R: Request + Clone>(
        &self,
        dests: Vec<Dest>,
        req: R,
        timeout: Duration,
    ) -> (Vec<(Dest, R::Reply)>, Vec<Dest>) {
        use tokio::sync::oneshot::error::TryRecvError;

        let mut replies = Vec::new();
        let mut failed = Vec::new();

        // Scatter: sync-resolve + non-blocking send per dest, keeping each dest
        // paired with its reply receiver.
        let mut pending: Vec<(Dest, tokio::sync::oneshot::Receiver<Term>)> = Vec::new();
        for dest in dests {
            let Ok(send_dest) = dest_to_send_dest(dest.clone().into_dest(), self.eval.node())
            else {
                failed.push(dest); // {global,_}/{via,_,_}: no blocking resolver
                continue;
            };
            let alias = self.eval.mint_alias();
            let envelope = build_gen_call_envelope(self.eval.caller(), &alias, req.clone());
            let (tx, rx) = tokio::sync::oneshot::channel::<Term>();
            let sender = CompletionSender::new(move |term| {
                let _ = tx.send(term);
            });
            match self
                .eval
                .try_request_call(alias, sender, send_dest, envelope)
            {
                Ok(()) => pending.push((dest, rx)),
                Err(_) => failed.push(dest),
            }
        }

        // Gather: poll every receiver against one deadline.
        let deadline = std::time::Instant::now() + timeout;
        while !pending.is_empty() {
            let mut still = Vec::with_capacity(pending.len());
            for (dest, mut rx) in pending.drain(..) {
                match rx.try_recv() {
                    Ok(term) => match decode_call_reply::<R::Reply>(&term) {
                        Ok(reply) => replies.push((dest, reply)),
                        Err(_) => failed.push(dest),
                    },
                    Err(TryRecvError::Empty) => still.push((dest, rx)),
                    Err(TryRecvError::Closed) => failed.push(dest),
                }
            }
            pending = still;
            if pending.is_empty() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                failed.extend(pending.drain(..).map(|(dest, _rx)| dest));
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        (replies, failed)
    }

    /// Send `msg` to `to` (no reply), awaiting ingress capacity (v0.8 C3). The
    /// fire-and-forget BEAM `!`: a bare send lands in the target's mailbox (a
    /// gen_server sees it as `handle_info`). `{global, _}` / `{via, _, _}` dests
    /// are resolved via `Mod:whereis_name` eval (bounded by
    /// [`Self::RESOLVE_TIMEOUT`]).
    pub async fn send(&self, to: impl IntoDest, msg: &impl Encode) -> Result<(), SendError> {
        let dest = self
            .resolve_dest(to.into_dest(), Self::RESOLVE_TIMEOUT)
            .await
            .map_err(SendError::Resolve)?;
        let term = OffHeapTerm::detach(&encode_to_term(msg)).into_term();
        self.eval
            .send(dest, term)
            .await
            .map_err(SendError::Dispatch)
    }

    /// The default bound on a `{global,_}`/`{via,_,_}` resolver eval for a
    /// `Node::send` (which carries no timeout of its own).
    const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

    /// Resolve a [`Dest`] to a [`SendDest`]. `Pid`/`Name`/`{Name,Node}` map
    /// directly; `{global, Name}` / `{via, Mod, Name}` resolve to a pid via
    /// `global:whereis_name(Name)` / `Mod:whereis_name(Name)` eval (the off-VM
    /// resolver -- resolution IS eval by definition). A registry that returns a
    /// non-pid (`undefined`) is a resolution failure.
    async fn resolve_dest(&self, dest: Dest, timeout: Duration) -> Result<SendDest, ResolveError> {
        match dest {
            Dest::Pid(pid) => Ok(pid_to_send_dest(pid, self.eval.node())),
            Dest::Name(name) => Ok(SendDest::LocalName(name)),
            Dest::NameOnNode(name, node) => Ok(name_to_send_dest(name, node, self.eval.node())),
            Dest::Global(name) => self.resolve_whereis("global", &name, timeout).await,
            Dest::Via(module, name) => self.resolve_whereis(module.as_str(), &name, timeout).await,
        }
    }

    /// Eval `module:whereis_name(Name)` and map its pid result by locality.
    async fn resolve_whereis(
        &self,
        module: &str,
        name: &OffHeapTerm,
        timeout: Duration,
    ) -> Result<SendDest, ResolveError> {
        let outcome = self
            .eval_outcome(
                module,
                "whereis_name",
                vec![name.as_term().clone()],
                timeout,
            )
            .await
            .map_err(|source| ResolveError::Eval {
                module: module.to_owned(),
                source,
            })?;
        match outcome.view() {
            ReprView::Pid(pid) => Ok(pid_to_send_dest(pid.inner().clone(), self.eval.node())),
            other => Err(ResolveError::NotPid {
                module: module.to_owned(),
                returned: format!("{other:?}"),
            }),
        }
    }

    /// Spawn a native Rust gen_server `G` on the running VM, registered under
    /// `name`, and return its pid (v0.8 C3). The C1 service home reached off-VM:
    /// the actual spawn (mint pid + register + `G::init` + launch the drive task)
    /// runs on the scheduler thread through the C1 `SpawnChildRequest` seam --
    /// under `&mut Scheduler`, `catch_unwind`-guarded -- and the drive task rides
    /// the VM's own runtime (`Handle::current()` on the entered scheduler thread).
    ///
    /// Blocking: the caller parks until the scheduler runs the factory and
    /// replies. A setup operation, not a hot path; run it off any tokio worker.
    pub fn spawn_gen_server<G>(&self, name: Atom, init_args: EtfTerm) -> Result<Pid, SpawnError>
    where
        G: GenServer + 'static,
    {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            spawn_gen_server::<G>(
                scheduler,
                name,
                init_args,
                &tokio::runtime::Handle::current(),
            )
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        self.spawn_child
            .send(SpawnChildRequest {
                factory,
                reply: reply_tx,
            })
            .map_err(|_| SpawnError::SchedulerGone)?;
        reply_rx
            .recv()
            .map_err(|_| SpawnError::SchedulerGone)?
            .map_err(map_gen_server_spawn_error)
    }

    /// Spawn a [`TypedGenServer`] whose callbacks receive decoded protocol
    /// values.
    /// The caller constructs the service with ordinary Rust values before
    /// spawning it. The spawn itself has the same blocking contract as
    /// [`Node::spawn_gen_server`].
    pub fn spawn_typed_gen_server<T>(&self, name: Atom, service: T) -> Result<Pid, SpawnError>
    where
        T: TypedGenServer,
    {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            crate::spawn_typed_gen_server(
                scheduler,
                name,
                service,
                &tokio::runtime::Handle::current(),
            )
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        self.spawn_child
            .send(SpawnChildRequest {
                factory,
                reply: reply_tx,
            })
            .map_err(|_| SpawnError::SchedulerGone)?;
        reply_rx
            .recv()
            .map_err(|_| SpawnError::SchedulerGone)?
            .map_err(map_gen_server_spawn_error)
    }

    /// Spawn a Home 3 async-tier process (v0.8 D1): a tokio task that IS a pid.
    /// Returns its pid once init is acked (P3 handshake). The `spec`'s body runs
    /// as a task on the VM's runtime, waits on its mailbox with `ctx.recv()`, and
    /// answers a `Delivery::Call` via `from.reply_via(&node, value)`.
    ///
    /// Blocking: the caller parks until the scheduler runs the spawn factory AND
    /// the body acks init (its first `recv` / `ready` / completion), bounded by
    /// the spec's [`init_timeout`](ProcessSpec::init_timeout) (default infinity).
    /// A body that raises or panics before acking is a typed
    /// [`SpawnProcessError::InitFailed`], distinct from a running child that
    /// crashed. Run it off any tokio worker (it blocks).
    pub fn spawn_async(&self, spec: ProcessSpec) -> Result<Pid, SpawnProcessError> {
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let init_timeout = spec.init_timeout;
        let factory = match spec.kind {
            SpecKind::Async(body) => {
                async_spawn_factory(body, spec.name, spec.link_to_parent, spec.trap_exit, latch)
            }
            SpecKind::Thread(_) => {
                return Err(SpawnProcessError::Spawn(
                    "a thread-tier spec was passed to spawn_async; use spawn_thread".into(),
                ));
            }
            SpecKind::Sync(_) => {
                return Err(SpawnProcessError::Spawn(
                    "a fiber (sync) spec was passed to spawn_async; use spawn_sync".into(),
                ));
            }
        };
        let pid = self.run_spawn_factory(factory)?;
        self.await_init(pid, ack_rx, init_timeout)
    }

    /// Spawn a Home 2 FIBER process (v0.8 D3): a VM-owned coroutine stack that
    /// IS a pid, running blocking-STYLE Rust IN the scheduler. The body waits on
    /// its mailbox with the [`Fiber`](dreamvm_fiber::Fiber) receive verbs
    /// (`fib.recv()` / `recv_for` / `recv_refs` / `sleep`) and returns
    /// `Result<(), ExitReason>` (the closure's return IS the exit reason).
    ///
    /// Blocking + the same init handshake (P3) and exit contract (P1/P5) as
    /// [`spawn_async`](Self::spawn_async): the caller parks until the fiber acks
    /// init (its first receive verb / completion), bounded by the spec's
    /// [`init_timeout`](ProcessSpec::init_timeout); an `Err`/panic before the
    /// ack is a typed [`SpawnProcessError::InitFailed`]. `stack_size` sets the
    /// coroutine stack (default 1 MiB). Run it off any tokio worker (it blocks).
    ///
    /// The fiber body reaches VM effects through the `Fiber` handle: the receive
    /// verbs plus `self_pid` / `send` / `call` (D3 inc 6). To REPLY it routes
    /// through a captured `Node` (`ReplyTo::reply_via`); `eval`/`monitor`/timers
    /// are still deferred (`docs/rust-interop/known-issues.md`).
    pub fn spawn_sync(&self, spec: ProcessSpec) -> Result<Pid, SpawnProcessError> {
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let init_timeout = spec.init_timeout;
        let stack_bytes = spec
            .stack_bytes
            .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES);
        let factory = match spec.kind {
            SpecKind::Sync(body) => sync_spawn_factory(
                body,
                spec.name,
                spec.link_to_parent,
                spec.trap_exit,
                stack_bytes,
                latch,
            )?,
            SpecKind::Async(_) | SpecKind::Thread(_) => {
                return Err(SpawnProcessError::Spawn(
                    "a non-fiber spec was passed to spawn_sync; use spawn_async / spawn_thread"
                        .into(),
                ));
            }
        };
        let pid = self.run_spawn_factory(factory)?;
        self.await_init(pid, ack_rx, init_timeout)
    }

    /// Spawn a Home 4 thread-tier process (v0.8 D2): a bounded-pool OS thread
    /// that IS a pid. Genuine blocking is legal in the body (the home for
    /// FFI-heavy / blocking-C code); it waits on its mailbox with `ctx.recv()` /
    /// `ctx.recv_timeout(..)`.
    ///
    /// Backpressure at spawn (P6, the correctness bound): a permit is taken from
    /// the shared [`ThreadTierPool`](crate::ThreadTierPool) BEFORE the OS thread
    /// is created; spawning past the ceiling returns
    /// [`SpawnProcessError::PoolSaturated`] immediately -- never thread-per-call,
    /// never silent queueing. The permit is returned when the thread exits.
    ///
    /// Blocking + the same init handshake (P3) and exit contract (P1/P5) as
    /// [`spawn_async`](Self::spawn_async). Run it off any tokio worker.
    pub fn spawn_thread(&self, spec: ProcessSpec) -> Result<Pid, SpawnProcessError> {
        // Acquire the pool permit up front so a saturated pool fails fast, before
        // any scheduler round-trip (the loud correctness bound).
        let permit = self
            .thread_pool
            .try_acquire()
            .ok_or(SpawnProcessError::PoolSaturated)?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let init_timeout = spec.init_timeout;
        let factory = match spec.kind {
            SpecKind::Thread(body) => thread_spawn_factory(
                body,
                spec.name,
                spec.link_to_parent,
                spec.trap_exit,
                latch,
                permit,
            ),
            SpecKind::Async(_) => {
                return Err(SpawnProcessError::Spawn(
                    "an async-tier spec was passed to spawn_thread; use spawn_async".into(),
                ));
            }
            SpecKind::Sync(_) => {
                return Err(SpawnProcessError::Spawn(
                    "a fiber (sync) spec was passed to spawn_thread; use spawn_sync".into(),
                ));
            }
        };
        let pid = self.run_spawn_factory(factory)?;
        self.await_init(pid, ack_rx, init_timeout)
    }

    /// Push a built spawn factory through the C1 [`SpawnChildRequest`] seam and
    /// block for the minted pid (the fast half of a tier spawn: the factory
    /// returns the pid immediately, never blocking on init).
    fn run_spawn_factory(&self, factory: SpawnChildFactory) -> Result<Pid, SpawnProcessError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.spawn_child
            .send(SpawnChildRequest {
                factory,
                reply: reply_tx,
            })
            .map_err(|_| SpawnProcessError::SchedulerGone)?;
        reply_rx
            .recv()
            .map_err(|_| SpawnProcessError::SchedulerGone)?
            .map_err(SpawnProcessError::Spawn)
    }

    /// Block on the init handshake for a just-spawned tier process (P3): wait for
    /// the body's `InitAck` under `init_timeout`. A finite timeout expiring kills
    /// the pid and returns [`SpawnProcessError::InitTimeout`].
    fn await_init(
        &self,
        pid: Pid,
        ack_rx: std::sync::mpsc::Receiver<InitAck>,
        init_timeout: Option<Duration>,
    ) -> Result<Pid, SpawnProcessError> {
        let ack = match init_timeout {
            None => ack_rx
                .recv()
                .map_err(|_| SpawnProcessError::SchedulerGone)?,
            Some(dur) => match ack_rx.recv_timeout(dur) {
                Ok(ack) => ack,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    self.kill_pid(pid);
                    return Err(SpawnProcessError::InitTimeout);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(SpawnProcessError::SchedulerGone);
                }
            },
        };
        match ack {
            InitAck::Ready => Ok(pid),
            InitAck::Failed(reason) => Err(SpawnProcessError::InitFailed { reason }),
        }
    }

    /// Kill a pid through the child-spawn seam (the only scheduler-mutating door
    /// a `Node` holds): a factory that `exit_process`es it with `kill`. Used on
    /// an init-timeout so an abandoned, still-initialising task does not linger.
    fn kill_pid(&self, pid: Pid) {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let factory: SpawnChildFactory = Box::new(move |sched: &mut Scheduler| {
            sched
                .process_table_mut()
                .exit_process(&pid, dreamvm_process::ExitReason::Kill);
            Ok(pid.clone())
        });
        let _ = self.spawn_child.send(SpawnChildRequest {
            factory,
            reply: reply_tx,
        });
        let _ = reply_rx.recv();
    }
}

/// The runtime side of the [`ReplyHost`] inversion (v0.8 D1): a `Node` delivers
/// an off-`Env` tier reply. Routes `target` by shape, matching
/// `reply_gen_call`'s alias-vs-pid split -- a pid target is a local/remote
/// mailbox send, an alias-ref target routes through the local (or peer) alias
/// registry so the OTP 24+ deactivate-on-timeout hygiene holds (a late reply to
/// a spent alias drops BEAM-faithfully).
impl ReplyHost for Node {
    type Error = SendError;

    fn deliver(&self, target: Term, msg: Term) -> Result<(), SendError> {
        let dest = reply_target_to_send_dest(&target, self.eval.node())?;
        let term = OffHeapTerm::detach(&msg).into_term();
        self.eval.try_send(dest, term).map_err(SendError::Dispatch)
    }
}

/// Map a `reply_via` target term (a pid or an alias ref, per
/// [`ReplyTo::into_reply_message`](dreamvm_messaging::ReplyTo)) to the substrate
/// [`SendDest`], keyed on locality exactly as `reply_gen_call` is.
fn reply_target_to_send_dest(target: &Term, local_node: &Atom) -> Result<SendDest, SendError> {
    if let Some(pid) = target.as_pid() {
        return Ok(pid_to_send_dest(pid.inner().clone(), local_node));
    }
    if let Some(r) = target.as_reference() {
        let alias = r.inner().clone();
        return Ok(if alias.node() == local_node {
            SendDest::LocalAliasRef { alias_ref: alias }
        } else {
            SendDest::AliasRef {
                peer_node: alias.node().clone(),
                alias_ref: alias,
            }
        });
    }
    Err(SendError::BadReplyTarget)
}

/// Why a [`Node::spawn_async`] (or the thread-tier twin) did not produce a live
/// process (v0.8 D1/D2).
#[derive(Debug)]
pub enum SpawnProcessError {
    /// The scheduler's child-spawn channel is closed, or it dropped the reply
    /// (the VM is gone).
    SchedulerGone,
    /// The spawn factory failed on the scheduler thread (a caught panic, or a
    /// setup error building the process).
    Spawn(ChildSpawnError),
    /// The body raised or panicked BEFORE acking init: a typed init failure,
    /// distinct from a running child that crashed. `reason` is the rendered
    /// exit/panic reason.
    InitFailed {
        /// The rendered reason the body failed init with.
        reason: String,
    },
    /// The init timeout elapsed before the body acked. The pid has been killed.
    InitTimeout,
    /// The thread-tier pool is at its ceiling: no permit was free to spawn the
    /// OS thread (a loud correctness bound -- never silent queueing). Retry after
    /// a thread-tier process exits and returns its permit.
    PoolSaturated,
}

impl std::fmt::Display for SpawnProcessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SchedulerGone => write!(f, "spawn scheduler channel closed"),
            Self::Spawn(error) => write!(f, "tier process spawn failed: {error}"),
            Self::InitFailed { reason } => write!(f, "tier process init failed: {reason}"),
            Self::InitTimeout => write!(f, "tier process init timed out (pid killed)"),
            Self::PoolSaturated => write!(f, "thread tier pool saturated"),
        }
    }
}

impl std::error::Error for SpawnProcessError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// Why a [`Node::spawn_gen_server`] failed.
#[derive(Debug)]
pub enum SpawnError {
    /// The scheduler's child-spawn channel is closed, or it dropped the reply
    /// (the VM is gone).
    SchedulerGone,
    /// The service's constructor or `GenServer::init` callback returned a BEAM
    /// reason term. The exact term is retained so callers can inspect or relay
    /// it without parsing an error message.
    InitFailed {
        /// The reason returned by the service.
        reason: EtfTerm,
    },
    /// The spawn ran but failed (init raised, name already registered, ...).
    Spawn(ChildSpawnError),
}

fn map_gen_server_spawn_error(error: ChildSpawnError) -> SpawnError {
    match error.downcast::<GenServerError<dreamvm_node_substrate::SubstrateError>>() {
        Ok(error) => match *error {
            GenServerError::InitFailed { reason } => SpawnError::InitFailed { reason },
            other => SpawnError::Spawn(Box::new(other)),
        },
        Err(error) => SpawnError::Spawn(error),
    }
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SchedulerGone => write!(f, "spawn scheduler channel closed"),
            Self::InitFailed { reason } => {
                write!(f, "gen_server init failed: {reason:?}")
            }
            Self::Spawn(error) => write!(f, "gen_server spawn failed: {error}"),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(error) => Some(error.as_ref()),
            Self::SchedulerGone | Self::InitFailed { .. } => None,
        }
    }
}

/// Why a `{global, _}` or `{via, _, _}` destination could not be resolved.
#[derive(Debug)]
pub enum ResolveError {
    /// Calling the destination registry's `whereis_name/1` failed.
    Eval {
        /// Registry module (`global` or the requested `via` module).
        module: String,
        /// The eval failure.
        source: EvalError,
    },
    /// The registry returned a value other than a pid.
    NotPid {
        /// Registry module (`global` or the requested `via` module).
        module: String,
        /// The returned value, rendered for diagnostics.
        returned: String,
    },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eval { module, source } => {
                write!(f, "{module}:whereis_name/1 failed: {source}")
            }
            Self::NotPid { module, returned } => {
                write!(f, "{module}:whereis_name/1 returned {returned}, not a pid")
            }
        }
    }
}

impl std::error::Error for ResolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Eval { source, .. } => Some(source),
            Self::NotPid { .. } => None,
        }
    }
}

/// Why a [`Node::call`] did not produce a decoded reply.
#[derive(Debug)]
pub enum CallError {
    /// The call could not be queued onto the VM's ingress lane.
    Dispatch(EvalDispatchError),
    /// The timeout elapsed before the server replied (the alias was
    /// unregistered). A crashed / absent server also surfaces here.
    Timeout,
    /// The reply channel closed with no value (the VM shut down mid-call).
    Closed,
    /// The reply did not decode into the requested reply type.
    Decode(ConvError),
    /// The reply did not have the `{Tag, Reply}` gen-call shape.
    InvalidReply(String),
    /// A `{global,_}`/`{via,_,_}` dest could not be resolved to a pid (the
    /// `whereis_name` eval failed, or returned a non-pid). The blocking twin
    /// `call_blocking` reports these dests as [`Self::UnresolvedDest`] instead
    /// (it cannot await the resolver).
    Resolve(ResolveError),
    /// The blocking-twin path was handed a `{global,_}`/`{via,_,_}` dest, which
    /// only the async `call` resolves.
    UnresolvedDest(DestError),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(e) => write!(f, "call dispatch failed: {e}"),
            Self::Timeout => write!(f, "call timed out"),
            Self::Closed => write!(f, "call reply channel closed with no value"),
            Self::Decode(error) => write!(f, "call reply decode failed: {error}"),
            Self::InvalidReply(detail) => write!(f, "invalid call reply: {detail}"),
            Self::Resolve(error) => write!(f, "call destination resolution failed: {error}"),
            Self::UnresolvedDest(e) => write!(f, "call destination unresolved: {e}"),
        }
    }
}

impl std::error::Error for CallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dispatch(error) => Some(error),
            Self::Decode(error) => Some(error),
            Self::Resolve(error) => Some(error),
            Self::UnresolvedDest(error) => Some(error),
            _ => None,
        }
    }
}

/// Why a [`Node::send`] could not be delivered.
#[derive(Debug)]
pub enum SendError {
    /// The send could not be queued onto the VM's ingress lane.
    Dispatch(EvalDispatchError),
    /// A `{global,_}`/`{via,_,_}` dest could not be resolved to a pid.
    Resolve(ResolveError),
    /// A `reply_via` target term was neither a pid nor an alias ref (a
    /// structurally invalid reply target -- unreachable for a `ReplyTo` built by
    /// `classify`, kept honest for the trait's open surface).
    BadReplyTarget,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(e) => write!(f, "send dispatch failed: {e}"),
            Self::Resolve(error) => write!(f, "send destination resolution failed: {error}"),
            Self::BadReplyTarget => {
                write!(f, "reply_via target was neither a pid nor an alias ref")
            }
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dispatch(error) => Some(error),
            Self::Resolve(error) => Some(error),
            _ => None,
        }
    }
}

/// Classify a pid for the local mailbox or distribution path.
fn pid_to_send_dest(pid: Pid, local_node: &Atom) -> SendDest {
    if pid.node() == local_node {
        SendDest::LocalPid(pid)
    } else {
        SendDest::RemotePid(pid)
    }
}

/// Classify a registered name for the local registry or distribution path.
fn name_to_send_dest(name: Atom, node: Atom, local_node: &Atom) -> SendDest {
    if &node == local_node {
        SendDest::LocalName(name)
    } else {
        SendDest::RemoteName { node, name }
    }
}

/// Map a directly addressable [`Dest`] onto the substrate's [`SendDest`].
/// `{global,_}` and `{via,_,_}` require async resolver calls and are rejected by
/// the blocking path.
fn dest_to_send_dest(dest: Dest, local_node: &Atom) -> Result<SendDest, DestError> {
    match dest {
        Dest::Pid(pid) => Ok(pid_to_send_dest(pid, local_node)),
        Dest::Name(name) => Ok(SendDest::LocalName(name)),
        Dest::NameOnNode(name, node) => Ok(name_to_send_dest(name, node, local_node)),
        Dest::Global(_) | Dest::Via(..) => Err(DestError::NeedsResolver),
    }
}

/// Build the OTP 24+ alias-form `'$gen_call'` envelope:
/// `{'$gen_call', {From, [alias | Ref]}, encode(Req)}`, detached off-heap for the
/// hop to the scheduler thread. `From` is the synthetic off-VM caller pid; the
/// `[alias | Ref]` tag carries the reply route (the same `Ref` the caller
/// registered as a channel alias).
fn build_gen_call_envelope<R: Request>(caller: &Pid, alias: &Ref, req: R) -> Term {
    let gen_call = Term::atom_indexed(AtomIndex::pack(mfa_atom("$gen_call"), 0, 0));
    let alias_tag = Term::cons(
        Term::atom_indexed(AtomIndex::pack(mfa_atom("alias"), 0, 0)),
        Term::reference(DreamRef::new(alias.clone())),
    );
    let from = Term::tuple(vec![Term::pid(DreamPid::new(caller.clone())), alias_tag]);
    let req_term = encode_owned_to_term(req);
    let envelope = Term::tuple(vec![gen_call, from, req_term]);
    OffHeapTerm::detach(&envelope).into_term()
}

/// Decode a `{Tag, Reply}` gen_call reply into `T`.
fn decode_call_reply<T: Decode>(msg: &Term) -> Result<T, CallError> {
    let reply = match msg.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        other => {
            return Err(CallError::InvalidReply(format!(
                "gen_call reply was not {{Tag, Reply}}: {other:?}"
            )));
        }
    };
    T::decode(TermRef::new(&reply)).map_err(CallError::Decode)
}

/// Intern an MFA atom. `Atom` interning is content-addressed and needs no VM
/// atom table, so this is safe off any thread.
fn mfa_atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid MFA atom")
}

/// Is `t` the atom `name`?
fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Walk a proper list into its elements. An improper tail (or a non-list) ends
/// the walk: callers here are reading OTP-produced lists, so a malformed tail
/// means the reply was not the shape we asked for, and the caller's own
/// `{Tag, ..}` check is what reports that.
fn cons_iter(list: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = list.clone();
    while let dreamvm_term::ReprView::Cons(head, tail) = cur.view() {
        out.push(head.clone());
        let next = tail.clone();
        cur = next;
    }
    out
}

/// The off-VM host for typed BEAM imports (`06-imports.md`): a `Node` runs an
/// `#[import]`'s MFA on a fresh crash-isolated runner and hands back the raw
/// outcome. An off-VM `Node` has no caller PROCESS to run on, so it always
/// evals (Rung 0) -- `reg.inline` is an in-VM optimization only an in-scheduler
/// `Env` host can honor. The blocking eval means an import must be called off
/// any tokio worker, exactly like [`Node::eval_blocking`].
impl ImportHost for Node {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
    ) -> Result<Term, ImportInfraError> {
        // Detach the wrapper-built arg terms off-heap before handing them to the
        // scheduler thread (the boundary-detach discipline).
        let detached: Vec<Term> = args
            .iter()
            .map(|t| OffHeapTerm::detach(t).into_term())
            .collect();
        let outcome = self
            .eval_blocking_raw(reg.module, reg.function, detached)
            .map_err(eval_error_to_infra)?;
        classify_import_outcome(outcome, reg)
    }
}

/// Map a `Node` eval TRANSPORT failure onto the import-boundary error. Crash
/// shapes never take this path -- [`Node::eval_blocking_raw`] hands them back
/// as terms for [`classify_import_outcome`] to classify structurally.
fn eval_error_to_infra(e: EvalError) -> ImportInfraError {
    match e {
        EvalError::Timeout => ImportInfraError::Timeout,
        EvalError::Crashed { reason } => ImportInfraError::Crashed { reason },
        EvalError::Dispatch(source) => ImportInfraError::Dispatch {
            source: Box::new(source),
        },
        EvalError::Closed => ImportInfraError::Closed,
        EvalError::Decode(error) => ImportInfraError::Decode(error),
        EvalError::InvalidReply(detail) => ImportInfraError::InvalidReply { detail },
    }
}

/// Classify a raw import outcome: a non-crash term passes through for the
/// generated wrapper to decode; an `{'EXIT', Reason}` crash becomes the
/// BEAM-shaped boundary error. `undef` is recognized STRUCTURALLY -- the
/// reason is `{undef, [{M, F, _, _} | _]}` naming the import's OWN target --
/// never by string matching (`"undefined"` inside an unrelated reason must
/// stay a [`ImportInfraError::Crashed`], and a callee that itself hit an
/// `undef` deeper in its call chain is the callee's crash, not a stale
/// import target).
fn classify_import_outcome(
    outcome: Term,
    reg: &BeamImportRegistration,
) -> Result<Term, ImportInfraError> {
    let reason = {
        let ReprView::Tuple(elems) = outcome.view() else {
            return Ok(outcome);
        };
        if elems.len() != 2
            || !matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "EXIT")
        {
            return Ok(outcome);
        }
        elems[1].clone()
    };
    if undef_names_target(&reason, reg) {
        return Err(ImportInfraError::Undef {
            module: reg.module.to_string(),
            function: reg.function.to_string(),
            arity: reg.arity,
        });
    }
    Err(ImportInfraError::Crashed {
        reason: format!("{reason:?}"),
    })
}

/// Whether `reason` is `{undef, [{M, F, _ArgsOrArity, _} | _]}` with the head
/// stacktrace entry naming the import's own target `M:F`.
fn undef_names_target(reason: &Term, reg: &BeamImportRegistration) -> bool {
    let ReprView::Tuple(parts) = reason.view() else {
        return false;
    };
    if parts.len() != 2
        || !matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "undef")
    {
        return false;
    }
    let ReprView::Cons(head, _tail) = parts[1].view() else {
        return false;
    };
    let ReprView::Tuple(entry) = head.view() else {
        return false;
    };
    entry.len() >= 3
        && matches!(entry[0].view(), ReprView::Atom(m) if m.atom().as_str() == reg.module)
        && matches!(entry[1].view(), ReprView::Atom(f) if f.atom().as_str() == reg.function)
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

/// Unwrap a `{Ref, Outcome}` eval reply to its `Outcome` term, crash shapes
/// included (the import boundary classifies those itself, structurally).
fn unwrap_reply(reply: &Term) -> Result<Term, EvalError> {
    match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => Ok(elems[1].clone()),
        other => Err(EvalError::InvalidReply(format!(
            "eval reply was not {{Ref, Outcome}}: {other:?}"
        ))),
    }
}

/// Unwrap a `{Ref, Outcome}` eval reply to its `Outcome` term, mapping the
/// `{'EXIT', Reason}` crash shape to [`EvalError::Crashed`].
fn outcome_of(reply: &Term) -> Result<Term, EvalError> {
    let outcome = unwrap_reply(reply)?;
    if let Some(reason) = exit_reason(&outcome) {
        return Err(EvalError::Crashed { reason });
    }
    Ok(outcome)
}

/// Unwrap + decode a `{Ref, Outcome}` eval reply into `T` (the blocking eval
/// path; the async path uses [`outcome_of`] then decodes).
fn decode_reply<T: Decode>(reply: &Term) -> Result<T, EvalError> {
    let outcome = outcome_of(reply)?;
    T::decode(TermRef::new(&outcome)).map_err(EvalError::Decode)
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

#[cfg(test)]
mod destination_tests {
    use super::*;

    fn atom(value: &str) -> Atom {
        Atom::from_utf8(value.as_bytes()).expect("valid atom")
    }

    fn pid(node: &str, id: u32) -> Pid {
        Pid::new(atom(node), id, 0, 1)
    }

    #[test]
    fn pid_destination_uses_locality() {
        let local_node = atom("dream@127.0.0.1");
        let local = pid(local_node.as_str(), 1);
        let remote = pid("peer@127.0.0.1", 2);

        assert_eq!(
            pid_to_send_dest(local.clone(), &local_node),
            SendDest::LocalPid(local)
        );
        assert_eq!(
            pid_to_send_dest(remote.clone(), &local_node),
            SendDest::RemotePid(remote)
        );
    }

    #[test]
    fn named_destination_uses_locality() {
        let local_node = atom("dream@127.0.0.1");
        let service = atom("service");
        let remote_node = atom("peer@127.0.0.1");

        assert_eq!(
            name_to_send_dest(service.clone(), local_node.clone(), &local_node),
            SendDest::LocalName(service.clone())
        );
        assert_eq!(
            name_to_send_dest(service.clone(), remote_node.clone(), &local_node),
            SendDest::RemoteName {
                node: remote_node,
                name: service,
            }
        );
    }
}
