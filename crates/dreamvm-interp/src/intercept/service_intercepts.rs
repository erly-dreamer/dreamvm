//! Service intercepts: init, net_kernel, hibernate and code status helpers.

use crate::*;

// ---------------------------------------------------------------------------
// Chain B -- call trace emission helper (part f)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// InitArgs -- the parsed command-line flags `init:get_argument/1` reads back.
// ---------------------------------------------------------------------------

/// The parsed `init:get_argument/1` / `init:get_arguments/0` flag table.
///
/// Mirrors OTP's contract: each flag name maps to a list of value-lists,
/// one entry per occurrence on the command line (the same flag can appear
/// multiple times). Flag names are stored without their leading `-`/`+`
/// since OTP's `init:get_argument(progname)` looks up `progname`, not
/// `-progname`.
///
/// Also carries the plain arguments populated by `-extra` on the command
/// line. OTP semantics: everything after the first `-extra` token is
/// treated as a plain argument; multiple `-extra` occurrences accumulate
/// their tokens in order; the full list is what `init:get_plain_arguments/0`
/// returns (`init.erl`, `parse_boot_args/1`).
///
/// Constructed by the CLI from the parsed `erly_config::VmArgs` and
/// threaded through the scheduler into each slot's [`ProcessBifCtx`]. A
/// missing flag is represented by absence from the map -- the lookup site
/// returns OTP's `error` shape.
#[derive(Debug, Clone, Default)]
pub struct InitArgs {
    /// Flag name (without leading `-`/`+`) -> per-occurrence value lists.
    pub flags: HashMap<String, Vec<Vec<String>>>,
    /// Flag occurrences in source order.
    ///
    /// OTP's `init:get_arguments/0` preserves command-line order, and callers
    /// such as `user_sup:check_flags/3` use that order to decide which shell
    /// or user-process flag wins. The map above serves direct
    /// `init:get_argument/1` lookups; this vector serves full-list walkers.
    pub ordered_flags: Vec<(String, Vec<String>)>,
    /// Plain arguments from `-extra` on the command line.
    ///
    /// OTP: everything after `-extra` is plain args; multiple `-extra`
    /// occurrences accumulate in order (see `init.erl:parse_boot_args/1`
    /// and the `-extra` docs at `init.erl:115-139`). Empty when no
    /// `-extra` flag was present. Returned as-is by
    /// `init:get_plain_arguments/0`.
    pub plain_arguments: Vec<String>,
    /// Concrete `.boot` path returned by `init:script_name/0`.
    ///
    /// The CLI resolves this before BEAM code runs so the BIF dispatch path
    /// never performs a synchronous filesystem query on a scheduler thread.
    script_name: Option<String>,
    /// Installation selected before boot, independent of later code-path edits.
    installation_root: Option<String>,
    /// Actual boot header identity; absent before a boot script is loaded.
    script_id: Option<Arc<(String, String)>>,
    /// Select the interactive Erlang shell path documented in
    /// `docs/design/observability/interactive-erl-shell.md`.
    ///
    /// When `false` (the default), DREAM injects `-user dreamvm_user_io` so
    /// OTP's `user_sup:check_flags/3` registers the lightweight DREAM
    /// io_server as `user`. When `true`, the injection is suppressed: the
    /// substrate-synthesised `user` answer is dropped from both
    /// `init:get_argument(user)` and `init:get_arguments/0`, and `user_sup`
    /// falls through to `{user_drv, start, []}` -- the real OTP shell stack
    /// driving `prim_tty`.
    ///
    /// Set from the CLI by `dreamvm erl` and by the `daemon --shell` flag.
    /// Not a `-flag` value in `flags`: there is no `-interactive_shell` token
    /// in OTP; this is DREAM's substrate switch for choosing between the
    /// non-interactive and interactive `user`-process arms.
    pub interactive_shell: bool,
    /// Effective naming mode for a statically named DREAM node.
    ///
    /// Native distribution deliberately withholds `-name` / `-sname` from the
    /// public init flag table so OTP's own distribution supervisor does not
    /// start. Keep the already-resolved typed mode separately so
    /// `net_kernel:longnames/0` still observes the effective node identity.
    node_name_mode: Option<dreamvm_config::NodeNameMode>,
    /// A VM-local configuration map seeded from inherited descriptor numbers.
    ///
    /// Running Erlang code can use arbitrary map keys through
    /// `init:set_configfd/2` and retrieve the same values with `init:get_configfd/1`.
    ///
    /// OTP's application controller stores these in the `init` process after
    /// consuming `-configfd`, so `init:restart/0,1` can reuse the value without
    /// reading a descriptor that has already reached EOF and been closed.
    ///
    /// CLI launch artifacts remain ETF until their first read into the VM.
    /// Values supplied by `init:set_configfd/2` stay in the canonical VM map
    /// so internal pid/reference and resource identity is not erased by an ETF
    /// round trip.
    pub(crate) config_descriptors: Arc<std::sync::RwLock<selected_config_fd::ConfigFdCache>>,
}

impl InitArgs {
    /// Empty -- the no-flags-supplied default. Boot paths that don't run
    /// through the CLI (unit tests, `call_function`) carry this shape.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from an iterator of `(flag_name, args)` pairs. Same-named flags
    /// preserve source order: each occurrence appends a value-list. Flag
    /// names that start with `-` or `+` get the leading sigil stripped so
    /// the lookup key matches OTP's `init:get_argument(progname)` shape.
    pub fn from_pairs<I, S>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (S, Vec<String>)>,
        S: AsRef<str>,
    {
        let mut flags: HashMap<String, Vec<Vec<String>>> = HashMap::new();
        let mut ordered_flags: Vec<(String, Vec<String>)> = Vec::new();
        for (name, args) in pairs {
            let key = name.as_ref();
            let key = key
                .strip_prefix('-')
                .or_else(|| key.strip_prefix('+'))
                .unwrap_or(key)
                .to_owned();
            flags.entry(key.clone()).or_default().push(args.clone());
            ordered_flags.push((key, args));
        }
        Self {
            flags,
            ordered_flags,
            plain_arguments: Vec::new(),
            script_name: None,
            installation_root: None,
            script_id: None,
            interactive_shell: false,
            node_name_mode: None,

            config_descriptors: Arc::new(std::sync::RwLock::new(Default::default())),
        }
    }

    /// Attach plain arguments (the `-extra` tail) to this `InitArgs`.
    ///
    /// Returns `self` with `plain_arguments` set to `args`, enabling a
    /// builder-style call at construction sites that have both flag pairs and
    /// plain args to record.
    pub fn with_plain_arguments(mut self, args: Vec<String>) -> Self {
        self.plain_arguments = args;
        self
    }

    /// Attach the concrete `.boot` path returned by `init:script_name/0`.
    ///
    /// Resolve a relative path against the boot working directory before
    /// attaching it, so later working-directory changes do not affect the result.
    pub fn with_script_name(mut self, script_name: impl Into<String>) -> Self {
        self.script_name = Some(script_name.into());
        self
    }

    /// Attach the installation root selected by the runtime launcher.
    ///
    /// Resolve this before BEAM execution. Code-path and working-directory
    /// changes must not change `code:root_dir/0` or the `init` root argument.
    pub fn with_installation_root(mut self, root: impl Into<String>) -> Self {
        self.installation_root = Some(root.into());
        self
    }

    /// Return the installation root prepared during runtime startup.
    pub fn installation_root(&self) -> Option<&str> {
        self.installation_root.as_deref()
    }

    /// Return the concrete `.boot` path prepared during runtime startup.
    pub fn script_name(&self) -> Option<&str> {
        self.script_name.as_deref()
    }

    /// Attach the actual boot script name and version returned by
    /// `init:script_id/0`. Helper scripts must not replace this identity.
    /// Before an owning boot script is loaded, the result is OTP's `[]`.
    pub fn with_script_id(mut self, name: String, version: String) -> Self {
        self.script_id = Some(Arc::new((name, version)));
        self
    }

    /// Mark this `InitArgs` as describing an interactive-shell boot.
    ///
    /// See [`InitArgs::interactive_shell`] for the semantic contract: when set
    /// to `true`, DREAM's `init:get_argument(user)` / `init:get_arguments/0`
    /// arms drop the synthesised `dreamvm_user_io` entry so OTP's
    /// `user_sup:check_flags/3` falls through to `{user_drv, start, []}`.
    pub fn with_interactive_shell(mut self, on: bool) -> Self {
        self.interactive_shell = on;
        self
    }

    /// Attach the effective naming mode owned by native distribution.
    pub fn with_node_name_mode(mut self, mode: Option<dreamvm_config::NodeNameMode>) -> Self {
        self.node_name_mode = mode;
        self
    }

    /// Attach the effective naming mode for a statically named embedded VM.
    ///
    /// This convenience keeps higher-level embedded assembly from depending
    /// directly on `dreamvm-config` merely to select long or short names.
    pub fn with_static_node_longnames(mut self, longnames: bool) -> Self {
        self.node_name_mode = Some(if longnames {
            dreamvm_config::NodeNameMode::Long
        } else {
            dreamvm_config::NodeNameMode::Short
        });
        self
    }

    /// Return the effective naming mode retained outside the public init flags.
    pub fn node_name_mode(&self) -> Option<dreamvm_config::NodeNameMode> {
        self.node_name_mode
    }

    /// Attach configuration terms read from inherited file descriptors.
    ///
    /// Repeated descriptor ids replace the prior value, matching the cache's
    /// identity by numeric descriptor rather than by the optional `.config`
    /// spelling accepted on the command line.
    pub fn with_config_descriptors<I>(self, descriptors: I) -> Self
    where
        I: IntoIterator<Item = (i32, erly_etf::Term)>,
    {
        self.config_descriptors
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .seed(descriptors);
        self
    }

    /// Lookup a flag by name. Returns the list of per-occurrence value
    /// lists if the flag was present, else `None`.
    pub fn get(&self, name: &str) -> Option<&Vec<Vec<String>>> {
        self.flags.get(name)
    }
}

pub(crate) fn resolve_hibernate3(
    x_regs: &[ProcessWord],
    proc_ctx: &Option<&mut ProcessBifCtx<'_, '_>>,
) -> HibernateSetup {
    let [module_word, function_word, arguments_word, ..] = x_regs else {
        return HibernateSetup::Badarg;
    };
    let Some(ctx) = proc_ctx.as_ref() else {
        return HibernateSetup::MalformedSource;
    };
    let Some(terms) = ctx.term_context else {
        return HibernateSetup::MalformedSource;
    };
    let shape = match terms.classify_hibernate3_arguments(
        *module_word,
        *function_word,
        *arguments_word,
        MAX_ARG,
    ) {
        Ok(shape) => shape,
        Err(_) => return HibernateSetup::MalformedSource,
    };
    let (module, function, arity) = match shape {
        dreamvm_process::ResidentHibernate3ArgumentShape::Ready {
            module,
            function,
            arity,
        } => (module, function, arity),
        dreamvm_process::ResidentHibernate3ArgumentShape::Badarg => {
            return HibernateSetup::Badarg;
        }
        dreamvm_process::ResidentHibernate3ArgumentShape::SystemLimit => {
            return HibernateSetup::SystemLimit;
        }
    };
    let Some(module_index) = ctx.atom_table.existing(module.as_str()) else {
        return HibernateSetup::MalformedSource;
    };
    let Some(function_index) = ctx.atom_table.existing(function.as_str()) else {
        return HibernateSetup::MalformedSource;
    };

    let mut args = Vec::new();
    if args.try_reserve_exact(arity).is_err() {
        return HibernateSetup::SystemLimit;
    }
    args.resize(arity, *arguments_word);
    if terms
        .project_hibernate3_arguments_into(*arguments_word, &mut args)
        .is_err()
    {
        return HibernateSetup::MalformedSource;
    }
    let arity = u32::try_from(arity).expect("MAX_ARG always fits a BEAM arity");

    if let Some((module, entry_ip)) = ctx.native_entry_lookup.and_then(|lookup| {
        lookup.lookup_native_entry(module_index.atom(), function_index.atom(), arity)
    }) {
        return HibernateSetup::Ready {
            entry_ip,
            module,
            args,
        };
    }
    let Some(module_table) = ctx.module_table else {
        return HibernateSetup::Undef;
    };
    let Some(target_module) = module_table.get(&module_index) else {
        return HibernateSetup::Undef;
    };
    let Some(entry_ip) = target_module
        .module()
        .resolve_function(function_index.atom(), arity)
    else {
        return HibernateSetup::Undef;
    };
    HibernateSetup::Ready {
        entry_ip,
        module: Arc::clone(target_module),
        args,
    }
}

/// Perform the `erlang:hibernate/3` stack discard and resume-context setup.
///
/// Mirrors OTP `erts_hibernate` (`beam_common.c`): the call stack is discarded
/// (so the resume function runs from an empty stack and the process terminates
/// when it returns -- "never returns to its caller"), the catch/try frames are
/// dropped (`c_p->catches = 0`), the expanded `Args` are laid into
/// `x_regs[0..arity]` (OTP's `arg_reg`), and execution is pointed at the
/// resolved `Module:Function/arity` entry. `dispatch_module` and the loop's
/// live `cur_module` are switched to the resume module so the next slot resumes
/// in the right instruction stream.
///
/// The heap full-sweep + shrink is not done here. The heap lives on the
/// scheduler's `Process`, so this returns the complete typed continuation the
/// scheduler uses to derive the live X-register prefix.
pub(crate) fn do_hibernate3(
    process: &mut ProcessImpl,
    cur_module: &mut ActiveExecutionModule,
    entry_ip: usize,
    target_mod: Arc<ActivatedExecutionModule>,
    args: &[ProcessWord],
) -> HibernateContinuation {
    process.assert_hibernate_entry_quiescent();
    process.record_saved_otp_argument_register_count(args.len());

    // Discard the call stack, locals, and catch/try frames (the OTP
    // `c_p->stop = c_p->hend - CP_SIZE; c_p->catches = 0` stack discard). The
    // discarded return and catch owners carry the callable-generation records
    // of every continuation `hibernate/3` promises never to resume. The active
    // owner is replaced with the direct resume module below.

    {
        *process.gates.selected_completed_call_trace_entry_mut() = None;
    }
    process.truncate_return_frames(0);
    process.y_stack.clear();
    process.y_top = 0;
    process.restore_stack_words(0);
    process.clear_catch_frames();

    // A higher-order BIF continuation is part of the caller that
    // `hibernate/3` promises never to return to. The caller-module stack is
    // parallel metadata for those entries and must disappear in the same
    // transition. Retaining either would keep abandoned terms and code alive,
    // and could incorrectly resume the old BIF after the target MFA returns.

    process.pending_callable_admission = None;
    process.pending_callable_admission_root = None;

    // Lay the expanded Args into X[0..arity] (OTP's `arg_reg`).
    if args.len() > process.x_regs.len() {
        process.x_regs.resize(args.len(), process.nil_value());
    }
    for (i, arg) in args.iter().enumerate() {
        process.x_regs[i] = *arg;
    }

    // Switch to the resume module and point at its entry. Persist
    // `dispatch_module` so the parked process resumes in the right module.
    drop(cur_module.replace(ExecutionModuleOwner::activated(target_mod)));
    process.dispatch_module = Some(cur_module.take());
    process.ip = entry_ip;

    // Mark the hibernate-parked state so a cross-process introspect served
    // while the process is parked reports OTP's `{erlang, hibernate, 3}` /
    // empty-stacktrace contract instead of the resume MFA the collapsed frame
    // now points at. Cleared at the next slot entry, the instant before the
    // resumed MFA runs (OTP keeps `c_p->current` at the hibernate BIF until the
    // process actually resumes).
    process.hibernate_park = Some(HibernateParkKind::Mfa);

    let continuation = HibernateContinuation::ResumeMfa {
        resume_ip: entry_ip,
        arity: args.len(),
    };
    process.assert_hibernate_handoff(continuation);
    continuation
}

/// Prepare `erlang:hibernate/0` under the exact current process heap.
pub(crate) fn do_hibernate0(
    process: &mut ProcessImpl,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    ok: &AtomIndex,
    resume_ip: usize,
) -> HibernateContinuation {
    process.assert_hibernate_entry_quiescent();
    process.record_saved_otp_argument_register_count(0);
    process.prepare_hibernate0_result(terms, ok);
    process.hibernate_park = Some(HibernateParkKind::Caller);
    let continuation = HibernateContinuation::ResumeCaller { resume_ip };
    process.assert_hibernate_handoff_with_current_terms(continuation, terms, ok);
    continuation
}

/// Per-VM interactive-shell boot-completion gate.
///
/// OTP's `shell:server/1` blocks on `init:notify_when_started/1` +
/// `init:wait_until_started/0` before evaluating its first line: `init` reports
/// `started` only once `do_boot` -- including the trailing
/// `{apply,{c,erlangrc,[]}}` -- has completed (see the "accessing the shell too
/// early could interfere with the boot procedure" note in `lib/stdlib/src/
/// shell.erl`). That is what makes an interactive `erl` observe `$HOME/.erlang`'s
/// effects on the very first prompt. This typed service owns the explicit
/// erlangrc ordering transition; the genuine registered init relay performs the resulting
/// notifications through ordinary BEAM sends.
///
/// The interactive CLI asks its scheduler to arm and complete this transition.
/// The gate handle never leaves scheduler/interpreter composition. Peer nodes,
/// `-noshell`, and tool launchers leave this ordering gate disarmed. Once an
/// actual system boot is admitted, notifications follow the original init
/// relay's internal and provided status. Compositions without system boot
/// continue to answer `started` immediately.
pub struct InitStartedGate {
    state: Mutex<InitStartedState>,
}

pub(crate) struct InitStartedState {
    /// An explicitly admitted system boot uses the original relay's phase.
    relay_lifecycle: bool,
    /// Armed only for the interactive `.erlang` boot; disarmed everywhere else.
    gating: bool,
    /// Set once the daemon signals boot complete (post-erlangrc).
    started: bool,
    /// Detached authored notification targets in subscription order. The real
    /// init relay performs each ordinary bang after boot completes.
    subscribers: Vec<dreamvm_term::OwnedTerm>,
}

impl InitStartedGate {
    /// Construct a disarmed gate.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InitStartedState {
                relay_lifecycle: false,
                gating: false,
                started: false,
                subscribers: Vec::new(),
            }),
        }
    }

    // A panic under this lock stays with the panicking caller. The notification
    // callback runs before any state mutation, so the recovered state is
    // coherent.
    fn lock(&self) -> std::sync::MutexGuard<'_, InitStartedState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Qualify notifications against an admitted system boot's original relay.
    ///
    /// This records only the boot admission purpose, not another status value.
    #[doc(hidden)]
    pub fn admit_relay_lifecycle(&self) {
        self.lock().relay_lifecycle = true;
    }

    pub(crate) fn uses_relay_notifications(&self) -> bool {
        let state = self.lock();
        state.relay_lifecycle && (!state.gating || state.started)
    }

    /// Arm this VM's interactive boot gate and discard stale subscribers.
    ///
    /// # Errors
    ///
    /// Returns the first target retirement panic after all stale targets have
    /// retired. Later retirement incidents are contained.
    pub fn arm(&self) -> std::thread::Result<()> {
        let retired = {
            let mut state = self.lock();
            state.gating = true;
            state.started = false;
            std::mem::take(&mut state.subscribers)
        };
        retire_init_notification_targets(retired)
    }

    // Prepare the answer before publishing the exact detached target. Registry
    // lookup and bang validation remain the real init relay's responsibility.
    pub(crate) fn prepare_notification<R>(
        &self,
        target: Option<&dreamvm_term::OwnedTerm>,
        prepare: impl FnOnce(bool) -> Result<R, ResidentStatelessBifFailure>,
    ) -> Result<Option<R>, ResidentStatelessBifFailure> {
        let mut state = self.lock();
        let started = !state.gating || state.started;
        if !started && target.is_none() {
            return Ok(None);
        }
        if !started {
            state
                .subscribers
                .try_reserve(1)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        }
        let result = prepare(started)?;
        if !started {
            state
                .subscribers
                .push(target.expect("armed notification owns its target").clone());
        }
        Ok(Some(result))
    }

    /// Mark this VM's boot complete and drain its waiting subscribers.
    ///
    /// A caller arriving after this transition observes `started` under the
    /// same lock, so there is no lost-wakeup window. A disarmed gate returns an
    /// empty list and remains in the default immediate-answer mode.
    pub fn mark_started(&self) -> Vec<dreamvm_term::OwnedTerm> {
        let mut state = self.lock();
        if !state.gating {
            return Vec::new();
        }
        state.started = true;
        std::mem::take(&mut state.subscribers)
    }
}

impl Drop for InitStartedGate {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let targets = std::mem::take(&mut state.subscribers);
        if let Err(incident) = retire_init_notification_targets(targets) {
            contain_inline_owned_drop(incident);
        }
    }
}

pub(crate) fn retire_init_notification_targets(targets: Vec<OwnedTerm>) -> std::thread::Result<()> {
    let mut first = None;
    for target in targets {
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(target)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                contain_inline_owned_drop(incident);
            }
        }
    }
    first.map_or(Ok(()), Err)
}

impl Default for InitStartedGate {
    fn default() -> Self {
        Self::new()
    }
}

/// Compute `net_kernel:longnames/0`'s answer from the init flags.
///
/// OTP semantics (`lib/kernel/src/net_kernel.erl::longnames/0`):
/// - Returns `true`    for the `longnames` name domain (`-name`).
/// - Returns `false`   for the `shortnames` name domain (`-sname`).
/// - Returns `ignored` when dist is not running.
///
/// OTP answers from `get(longnames)` in the running `net_kernel` process
/// (`net_kernel:init/1` does `put(longnames, ...)`, `handle_call(longnames,
/// ...)` reads it), so the answer describes the distribution that is RUNNING,
/// not the boot command line. `net_kernel:start([Name, shortnames])` on a node
/// that booted without `-name`/`-sname` therefore answers `false`, not
/// `ignored`.
///
/// DREAM has no `net_kernel` gen_server on non-distributed nodes; sending
/// a `gen_server:call` to the `net_kernel` registered name would deadlock.
/// The intercept reads the live per-VM name domain seeded by every
/// distribution bring-up, and never touches the process registry. The init
/// flags remain the fallback for direct/test construction paths that have no
/// VM registries installed.
///
/// Reading only the init flags is what made `slave:start/3,5` unusable on a
/// runtime-distributed node: its `case net_kernel:longnames() of ... ignored ->
/// exit(not_alive)` arm (`lib/stdlib/src/slave.erl`) fired on a node that was
/// already alive.
///
/// `peer.erl::exec/0` calls `net_kernel:longnames/0` to decide whether to
/// pass `-name` or `-sname` when spawning the peer node.  Without this
/// intercept the call falls through to `net_kernel.beam`, which immediately
/// sends to `net_kernel` (not registered), waits on a `receive`, and blocks
/// the scheduler thread.
///
/// OTP source: `lib/kernel/src/net_kernel.erl` `longnames/0`, `request/1`,
///             `retry_request_maybe/1`.
pub(crate) fn dispatch_net_kernel(
    func_name: &str,
    arity: u32,
    init_args: Option<&InitArgs>,
) -> Option<erly_symbols::Atom> {
    match (func_name, arity) {
        // net_kernel:longnames() -> true | false | ignored
        ("longnames", 0) => {
            // The running distribution is the authority. A node made
            // distributed by `net_kernel:start/1,2` has no `-name`/`-sname` in
            // its init flags, so the flag reads below would answer `ignored`
            // for a live node.
            let from_init_args = || -> &'static [u8] {
                match init_args {
                    Some(args)
                        if args.node_name_mode() == Some(dreamvm_config::NodeNameMode::Long) =>
                    {
                        b"true"
                    }
                    Some(args)
                        if args.node_name_mode() == Some(dreamvm_config::NodeNameMode::Short) =>
                    {
                        b"false"
                    }
                    // OTP resolves mixed command lines to short names regardless
                    // of flag order. Keep that rule in the fallback used by
                    // direct/test construction paths that retain the raw flags.
                    Some(args) if args.get("sname").is_some() => b"false",
                    Some(args) if args.get("name").is_some() => b"true",
                    _ => b"ignored",
                }
            };
            let answer: &[u8] = match dreamvm_bif_erlang::lifecycle::node_name_domain() {
                Some(true) => b"true",
                Some(false) => b"false",
                None => from_init_args(),
            };
            Some(erly_symbols::Atom::from_utf8(answer).expect("static atom"))
        }
        // net_kernel:dflag_unicode_io(Pid) -> true
        //
        // OTP's `io.erl::bc_req/3` calls this to decide whether to send an
        // io_request with an explicit encoding field (true -> send as-is, e.g.
        // `{get_line, unicode, Prompt}`) or strip the encoding for backward
        // compatibility (false -> `{get_line, Prompt}`). DREAM's local
        // file_io_server processes are always unicode-capable; returning `true`
        // keeps the 3-element form intact so `file_io_server:io_request/2`
        // routes to the correct arity-3 clause instead of the arity-2
        // backward-compat clause (which only handles bare-atom requests like
        // `{setopts, Opts}` and `{get_line, Prompt}`).
        //
        // OTP source: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1` is a
        // NIF stub (`erlang:nif_error(undef)`) -- DREAM cannot run it. Returning
        // `true` is the correct answer for all local processes in a DREAM node
        // (single-tenant, always unicode). The `false` path in `bc_req` is a
        // backward-compat shim for pre-OTP-R16 nodes; it is never needed here.
        ("dflag_unicode_io", 1) => {
            Some(erly_symbols::Atom::from_utf8(b"true").expect("static atom"))
        }
        _ => None,
    }
}

/// OTP layouts each library as `<root>/lib/<app>-<vsn>/ebin/`; walking up
/// two levels from such an `ebin` entry yields the lib dir, and one more
/// yields the root.
///
/// Sampling the FIRST entry alone would be fragile: a `-pa /tmp/myapp/ebin`
/// override prepended by the user would derive `/tmp` as the root (wrong --
/// `/tmp` has no `lib/<app>-<vsn>` layout). Instead, scan the path for the
/// first entry whose grandparent (`<...>/lib`) is literally named `lib`;
/// that entry is necessarily inside an OTP-layout install. Returns `None`
/// when no such entry exists -- the intercept then falls back to OTP's
/// `error` shape.
///
/// Skipping the verification entry by entry keeps the answer correct even
/// when `-pa` prepends override paths that come from outside the OTP root.
pub(crate) fn derive_otp_root_from_code_path(
    code_path: &dreamvm_code_server::CodePath,
) -> Option<String> {
    for entry in code_path.get_path() {
        let Some(lib_dir) = entry.parent().and_then(|p| p.parent()) else {
            continue;
        };
        if lib_dir.file_name() != Some(std::ffi::OsStr::new("lib")) {
            continue;
        }
        if let Some(root) = lib_dir.parent() {
            let root_str = root.to_string_lossy();
            if root_str == dreamvm_code_server::EMBEDDED_OTP_ROOT
                && let Some(materialized) = code_path
                    .embedded_otp_archive()
                    .and_then(|a| a.materialize_to_disk().ok())
            {
                return Some(materialized.to_string_lossy().into_owned());
            }
            return Some(root_str.into_owned());
        }
    }
    if let Some(materialized) = code_path
        .embedded_otp_archive()
        .and_then(|a| a.materialize_to_disk().ok())
    {
        return Some(materialized.to_string_lossy().into_owned());
    }
    None
}

/// Compute `init:get_argument(Flag)`'s answer.
///
/// Returns `Some(atom("error"))` for an unknown atom flag (matching OTP's
/// `init.erl` "flag not set" return) and `None` for non-atom inputs so
/// the caller falls through to the regular module-dispatch path.
///
/// Special-cased flags:
/// - `root` -> `{ok, [[Root]]}` when the OTP root can be derived from the
///   code path; OTP's `code:do_start/0:1686` badmatches `{ok,[[Root0]]}`
///   against the result, so this must resolve cleanly for kernel boot.
/// - `user` -> checks `init_args` first (so `-user peer` from peer.erl wins);
///   falls back to `{ok, [["dreamvm_user_io"]]}` -- directs `user_sup` to
///   call `dreamvm_user_io:start/0`, which registers a lightweight io_server
///   as `user`. Interactive boots leave the flag unset so OTP starts its real
///   `user_drv` stack.
///
/// `None` (fall-through) on a non-atom input mirrors OTP's behaviour:
/// in OTP, `init ! {self(), {get_argument, NotAnAtom}}` is
/// received by init's request loop but matches no clause; the caller
/// blocks forever on `receive {init, Rep}`. We can't replicate the
/// indefinite-block exactly, but autoload-then-undef is a more useful
/// signal than a silent wrong `error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InitGetArgumentAnswer {
    Error,
    Occurrences(Vec<Vec<String>>),
}

#[derive(Clone)]
pub(crate) enum SystemInfoSequentialTracerAnswer {
    False,
    Tracer(Pid),
}

#[derive(Clone)]
pub(crate) enum NetKernelResultAnswer {
    Error(erly_symbols::Atom),
}

#[derive(Clone, Copy)]
pub(crate) enum SelectedInitStopDecodeFailure {
    BadStatus,
    Allocation,
    Projection,
}

pub(crate) fn selected_init_stop_action(
    status: dreamvm_term::RegionSetTermRef<'_>,
) -> Result<dreamvm_bif_erlang::HaltAction, SelectedInitStopDecodeFailure> {
    use SelectedInitStopDecodeFailure as Failure;
    use dreamvm_bif_erlang::HaltAction;
    match status.as_number().map_err(|failure| match failure {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => Failure::Allocation,
        _ => Failure::Projection,
    })? {
        Some(dreamvm_term::RegionSetNumber::Small(value)) if value >= 0 => {
            return Ok(HaltAction::ExitCode((value & i64::from(i32::MAX)) as i32));
        }
        Some(dreamvm_term::RegionSetNumber::BigInt(value))
            if value.sign() != num_bigint::Sign::Minus =>
        {
            let low = value.iter_u32_digits().next().unwrap_or(0);
            return Ok(HaltAction::ExitCode((low & i32::MAX as u32) as i32));
        }
        Some(_) => return Err(Failure::BadStatus),
        None => {}
    }
    // init:stop/1 validates the entire proper byte list before sending it.
    // This receiver stage mirrors halt_2: its independent capacity is four
    // UTF-8 bytes per accepted codepoint, with at most 1023 codepoints.
    let mut slogan = String::new();
    slogan
        .try_reserve_exact(4 * 1023)
        .map_err(|_| Failure::Allocation)?;
    let mut invalid = false;
    let visit = status
        .visit_list(1023, |item| {
            let dreamvm_term::RegionSetListItem::Element(value) = item else {
                invalid = true;
                return false;
            };
            let Some(character) = value
                .as_small()
                .and_then(|value| u32::try_from(value).ok())
                .and_then(char::from_u32)
            else {
                invalid = true;
                return false;
            };
            let mut bytes = [0_u8; 4];
            let encoded = character.encode_utf8(&mut bytes);
            slogan.push_str(encoded);
            true
        })
        .map_err(|failure| match failure {
            dreamvm_term::RegionSetTermProjectionRejection::Allocation => Failure::Allocation,
            _ => Failure::Projection,
        })?;
    if invalid
        || !matches!(
            visit,
            dreamvm_term::RegionSetListVisit::Proper { .. }
                | dreamvm_term::RegionSetListVisit::Limit { .. }
        )
    {
        return Err(Failure::BadStatus);
    }
    Ok(HaltAction::SloganExit(slogan))
}

pub(crate) fn init_get_arguments_entries(
    root: Option<&str>,
    init_args: Option<&InitArgs>,
) -> Vec<(erly_symbols::Atom, Vec<String>)> {
    let atom = |s: &str| erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom");

    // Match `init:get_argument/1`'s answer: `root -> [<otp_root>]` when the
    // OTP root is derivable. `mode` uses the init_args value when present,
    // defaulting to `embedded`. `user` directs user_sup at dreamvm_user_io.
    //
    // A caller walking `init:get_arguments/0` must see the same keys as
    // `init:get_argument/1`, or pattern-match shape diverges.
    //
    // `user -> ["dreamvm_user_io"]`. OTP's user_sup:check_flags/3 sees
    // `{user, ["dreamvm_user_io"]}` and calls `dreamvm_user_io:start/0`,
    // which registers itself as `user` and enters the io_server receive
    // loop. This replaces the previous `{nouser, []}` synthesis that made
    // user_sup:init/1 return `ignore` and left `user` unregistered.
    //
    // If the operator passed an explicit `-user <mod>` flag, that wins
    // over the synthesised default (skipped in the loop below).
    let mut entries = Vec::new();
    if let Some(r) = root {
        entries.push((atom("root"), vec![r.to_owned()]));
    }
    // OTP never synthesises a `mode` entry: `init:get_arguments/0` lists only
    // flags the operator actually passed. Emit `{mode, [Value]}` iff `-mode`
    // was given, matching `get_argument/1`'s `error`-when-absent answer above.
    // (Synthesising `{mode, ["embedded"]}` by default was the same BEAM-compat
    // divergence the `get_argument/1` `mode` arm carried -- see that comment.)
    if let Some(mode_value) = init_args
        .and_then(|a| a.get("mode"))
        .and_then(|occs| occs.first())
        .and_then(|vals| vals.first())
    {
        entries.push((atom("mode"), vec![mode_value.to_owned()]));
    }
    // Whether the operator passed an explicit `-user <mod>` flag (appended
    // from init_args in the ordered-flags loop below) and whether this is an
    // interactive-shell boot. The synthetic `dreamvm_user_io` entry is gated
    // on both, and its *position* is load-bearing (see the late push below).
    let explicit_user = init_args
        .and_then(|a| a.get("user"))
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    // `-master Node` is itself a user-process selection: stock `user_sup`
    // starts a local relay to the master's registered `user`. Appending
    // DREAM's synthetic default after it would win `check_flags/3`'s
    // last-match-wins fold and silently replace that relay.
    let master_user_relay = init_args
        .and_then(|a| a.get("master"))
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let interactive_shell = init_args.is_some_and(|a| a.interactive_shell);

    // Append every command-line flag the operator passed. OTP's
    // `init:get_arguments/0` flattens multi-occurrence flags into the
    // same shape `{Flag, [Value]}` per occurrence. Each command-line
    // appearance gets one tuple, so a caller walking the list sees each
    // -pa entry as its own `{pa, [Dir]}`. Preserve source order because
    // `user_sup:check_flags/3` is order-sensitive. We skip `root` and
    // `mode` since those are already represented by the substrate entries.
    // `user` is skipped only when it was not explicitly supplied; explicit
    // `-user <mod>` belongs in this ordered stream.
    if let Some(args) = init_args {
        for (name, values) in &args.ordered_flags {
            if matches!(name.as_str(), "root" | "mode") {
                continue;
            }
            entries.push((atom(name), values.clone()));
        }
    }

    // Synthesise `user -> ["dreamvm_user_io"]` only when the operator did NOT
    // pass an explicit `-user` flag, AND only when we are NOT booting as an
    // interactive shell. Interactive-shell mode drops the entry so
    // `user_sup:check_flags/3` falls through to `{user_drv, start, []}`, the
    // real OTP unicode shell stack on top of `prim_tty`.
    //
    // The entry is appended LAST, after the operator's command-line flags,
    // because `user_sup:check_flags/3` is a last-match-wins fold and the
    // `-noshell` / `-noinput` suppressors map to `{user_drv, start, [#{
    // initial_shell => noshell, ...}]}`. If the synthetic `{user,
    // ["dreamvm_user_io"]}` came BEFORE `{noshell, []}`, the suppressor would
    // win the fold and bring up OTP's `user_drv`/`group`/`prim_tty` stack --
    // whose `-noshell` rendering derives `UnicodeMode` from the host locale
    // (UTF-8 under a `*.UTF-8` LANG), so `io:format("~ts", [[233]])` printed
    // `c3 a9` where C BEAM's non-interactive escript writes the bare latin1
    // byte `e9`. `escript` (which runs the `no_dot_erlang.boot` script, so
    // `user_sup:init/1` actually runs `check_flags`) tripped exactly this; the
    // lazy-load `erl -noshell` path was unaffected because it skips
    // `user_sup` and installs `dreamvm_user_io` directly. Appending the
    // synthetic entry last makes `dreamvm_user_io` (the no-TTY latin1
    // standard_io server) win the fold over the shell-suppressors, so every
    // `-noshell`/non-interactive boot routes output through the same latin1
    // server -- matching C BEAM. See the
    // `dream_escript_noshell_latin1_downcodes_like_otp` differential test.
    //
    // OTP authority: `lib/kernel/src/user_sup.erl::check_flags/3` --
    //   `{user, [User]} -> {list_to_atom(User), start, []}` and
    //   `{noshell, []} -> {user_drv, start, [#{initial_shell => noshell,
    //   input => cooked}]}`, both folded last-match-wins.
    if !explicit_user && !master_user_relay && !interactive_shell {
        entries.push((atom("user"), vec!["dreamvm_user_io".to_owned()]));
    }

    entries
}

pub(crate) fn embedded_virtual_file_info(
    info: dreamvm_code_server::EmbeddedFileMetadata,
) -> dreamvm_bif_file::VirtualFileInfo {
    dreamvm_bif_file::VirtualFileInfo {
        size: info.size,
        file_type: match info.file_type {
            dreamvm_code_server::EmbeddedFileType::Regular => {
                dreamvm_bif_file::VirtualFileType::Regular
            }
            dreamvm_code_server::EmbeddedFileType::Directory => {
                dreamvm_bif_file::VirtualFileType::Directory
            }
        },
        mode: info.mode,
    }
}

/// Resolve the DREAM installation root directory for `code:root_dir/0`.
///
/// Launcher-seeded installation metadata takes precedence and stays fixed for
/// the VM lifetime. Hosts without that metadata use the following fallback:
///   1. `$DREAM_ROOT` environment variable -- set by the installer or deployment
///      tooling, gives the exact root without heuristics.
///   2. `$DREAM_OTP_ROOT` environment variable -- the OTP install root the
///      launcher already resolves (from the same env var, an explicit
///      `--otp-root`, or the `erl` on PATH). `code:root_dir/0` is the OTP
///      *install* root, so this is the authoritative answer when DREAM runs the
///      pinned OTP/Elixir `.beam` set. It MUST win over the code-path heuristic:
///      a mix project's own `_build/<env>/lib/<app>/ebin` matches the OTP layout
///      the heuristic scans for, so without this the heuristic mis-derives the
///      root as `_build/<env>` and `code:lib_dir/0` returns `_build/<env>/lib`.
///      That broke `Mix.Compilers.Protocol`, which drops `:code.get_path()`
///      entries under `:code.lib_dir()`: the project's own ebin was filtered out
///      and project-local protocols were never consolidated.
///   3. Code-path derivation -- scan the code path for the first entry in an
///      OTP-layout `<root>/lib/<app>/ebin/` directory and return `<root>`.
///      This is the same heuristic `derive_otp_root_from_code_path` uses for
///      `init:get_argument(root)`.
///   4. Current working directory -- last resort; avoids a crash when neither
///      env var is set nor the code path has an OTP-layout entry. This happens
///      with `cargo run` and ad-hoc test invocations.
pub fn resolve_dream_root(
    code_path: Option<&dreamvm_code_server::CodePath>,
    init_args: Option<&InitArgs>,
) -> String {
    if let Some(root) = init_args.and_then(InitArgs::installation_root) {
        return root.to_owned();
    }
    // Priority 1: explicit command-line or init -root flag.
    if let Some(root) = init_args
        .and_then(|args| args.get("root"))
        .and_then(|occurrences| occurrences.last())
        .and_then(|occurrence| occurrence.first())
        .filter(|root| !root.is_empty())
    {
        return root.to_owned();
    }
    // Priority 2: explicit DREAM root override.
    if let Ok(root) = std::env::var("DREAM_ROOT")
        && !root.is_empty()
    {
        return root;
    }
    // Priority 3: the launcher-resolved OTP install root. This is the OTP
    // `root_dir` proper; it must beat the code-path heuristic, which a mix
    // project's `_build/<env>/lib/<app>/ebin` layout fools (see doc above).
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT")
        && !root.is_empty()
    {
        return root;
    }
    // Priority 4: derive from the code path.
    if let Some(path) = code_path
        && let Some(root) = derive_otp_root_from_code_path(path)
    {
        return root;
    }
    // Priority 5: current working directory.
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_owned())
}

/// Compute the OTP `module_status()` for a single module.
///
/// Returns a `&'static str` naming the status atom:
///
/// - `"not_loaded"` -- no `curr` generation in the registry.
/// - `"loaded"` -- module is loaded and the on-disk file (if any) has the
///   same MD5 checksum as the loaded generation.
/// - `"removed"` -- module is loaded but no `.beam` file can be found on the
///   current code path.
/// - `"modified"` -- module is loaded, a `.beam` file exists on the path, but
///   its MD5 differs from the loaded generation's MD5.
///
/// OTP source: `code.erl` (`module_status/2`, the
/// inner 2-arg helper called by both `module_status/0` and `module_status/1`).
///
/// Status rules (OTP parity, `code.erl:module_status/2`):
///
/// 1. `is_loaded(M) == false`        -> `not_loaded`
/// 2. `{file, preloaded}`            -> `loaded` (no recorded filename)
/// 3. `{file, cover_compiled}`       -> `which(M)` on path: not found ->
///    `removed`, else `modified` (Cover loads to memory; no `.beam` is written,
///    so any on-disk file is by definition a different version).
/// 4. `{file, []}` (empty path = generated code) -> `loaded`
/// 5. `{file, [_|_]}` (a real path): `which(M)` on current path:
///    - not found -> `removed`
///    - found: MD5 of disk file vs loaded repr -> same: `loaded`, different:
///      `modified`
///
/// Rule 3 became reachable once `code:load_binary/3` started preserving an atom
/// filename verbatim (the `cover` tool loads via `code:load_binary(M,
/// cover_compiled, Bin)`). A non-`cover_compiled` atom filename falls into the
/// `preloaded`-shaped "no on-disk source" case and reports `loaded`.
/// Read a loaded module's recorded file, falling back to the current code path.
/// OTP's public `code` APIs intentionally normalize both a clean miss and an
/// operational source failure, so this helper discards the typed read error at
/// that explicit compatibility boundary.
#[cfg(test)]
pub(crate) fn read_module_for_code_api(
    recorded_path: Option<std::path::PathBuf>,
    path: &dreamvm_code_server::CodePath,
    name: &erly_symbols::Atom,
) -> Option<dreamvm_code_server::ResolvedModule> {
    if let Some(filename) = recorded_path
        && let Ok(bytes) = std::fs::read(&filename)
    {
        return Some(dreamvm_code_server::ResolvedModule::raw(filename, bytes));
    }
    path.resolve_module(name).ok().flatten()
}

#[cfg(test)]
pub(crate) fn code_module_status(
    name: &erly_symbols::Atom,
    server: &dreamvm_code_server::CodeServer,
    path: &dreamvm_code_server::CodePath,
) -> &'static str {
    // Rule 1: not loaded at all.
    if !server.is_loaded(name) {
        return "not_loaded";
    }
    // Rule 2: no recorded filename -> preloaded / load_binary with no path.
    let source_path = server.source_path(name);
    let Some(recorded) = source_path else {
        return "loaded";
    };
    let empty_filename = match recorded {
        dreamvm_code_server::LoadedFilename::Path(p) => p.as_os_str().is_empty(),
        dreamvm_code_server::LoadedFilename::IntegerList(items) => items.is_empty(),
        dreamvm_code_server::LoadedFilename::Term(value) => value.is_portable_nil(),
        dreamvm_code_server::LoadedFilename::Atom(a) if a == "cover_compiled" => {
            // Rule 3: cover-compiled -- no .beam is written, so any file found
            // on the path is necessarily a different version (`modified`);
            // absent file is `removed`. OTP: `code.erl` module_status/2.
            return match path.which(name) {
                None => "removed",
                Some(_) => "modified",
            };
        }
        // Any other atom filename behaves like preloaded: no on-disk source.
        dreamvm_code_server::LoadedFilename::Atom(_) => return "loaded",
    };
    // Rule 4: empty recorded path -> generated code (OTP `{file, []}`).
    if empty_filename {
        return "loaded";
    }
    // Rule 5: OTP first probes file metadata. A file that exists but cannot be
    // read is `modified`, not `removed`: `beam_file_md5/2` yields `undefined`,
    // which differs from every loaded binary MD5. Verified against pinned OTP
    // 29.0.5 with a loaded `.beam` changed to mode 000 (the prim loader logged
    // `eacces`; `code:module_status/1` returned `modified`).
    if path.which(name).is_none() {
        return "removed";
    }
    match path.resolve_module(name) {
        Ok(Some(resolved)) => {
            // Compare the on-disk MD5 against the loaded generation's MD5.
            // Loaded-generation metadata carries the MD5 computed at load time; we parse
            // the disk bytes to get the current on-disk MD5.
            let disk_md5 = dreamvm_loader::parse_beam(&resolved.bytes)
                .ok()
                .map(|repr| repr.md5);
            let loaded_md5 = server
                .entry(name)
                .and_then(|entry| entry.info.as_ref())
                .map(|info| info.md5);
            if disk_md5.is_some() && loaded_md5 == disk_md5 {
                "loaded"
            } else {
                "modified"
            }
        }
        Ok(None) | Err(_) => "modified",
    }
}

/// Intercept an `erlang:Func/Arity` external call that needs scheduler-owned
/// state (code-server registry, atom table, runtime constants) and that the
/// pure `#[bif]` macro surface cannot reach. Returns `Some(Ok(term))` /
/// `Some(Err(exc))` when the MFA is handled; `None` when unrecognised so the
/// dispatch loop falls through to the pure `BifTable` (which is where the
/// many bread-and-butter `erlang:*` BIFs live).
///
/// This is the analogue of [`dispatch_code_bif`] for `erlang:*` and
/// `erts_internal:*` boot primitives that need scheduler-state access. New
/// scheduler-state-aware BIFs land here so the per-arm dispatch in the call
/// sites stays a single match.
///
/// `bif_resolver` is needed by the code-loading arms (`finish_loading/1`) to
/// lower a freshly-parsed `ModuleRepr` to a `DreamModule` -- the same lowering
/// `dispatch_code_bif` performs for `code:ensure_loaded`. The resolver is
/// always the scheduler's `BifTable`, threaded in from the call sites.
pub(crate) fn runtime_bif_may_intercept(module_name: &str, func_name: &str, arity: u32) -> bool {
    match module_name {
        "dreamvm_on_load_coordinator" => matches!((func_name, arity), ("finish", 2)),
        "erts_internal" => matches!(
            (func_name, arity),
            ("trace_pattern", 3 | 4)
                | ("erase_persistent_terms", 0)
                | ("scheduler_wall_time", 1)
                | ("purge_module", 2)
                | ("ets_raw_first", 1)
                | ("ets_raw_next", 2)
                | ("ets_super_user", 1)
                | ("ets_lookup_binary_info", 2)
                | ("notify_breakpoint_hit", 3)
        ),
        "erlang" => {
            if func_name == "halt" {
                return arity == 2;
            }
            if (func_name, arity) == ("list_to_atom", 1) {
                return false;
            }
            if matches!(
                (func_name, arity),
                ("list_to_existing_atom", 1)
                    | ("binary_to_atom", 2)
                    | ("binary_to_existing_atom", 2)
            ) {
                return false;
            }
            if (func_name, arity) == ("system_flag", 2) {
                return true;
            }
            matches!(
                (func_name, arity),
                ("trace_pattern", 2)
                    | ("get_module_info", 1)
                    | ("get_module_info", 2)
                    | ("finish_loading", 1)
                    | ("finish_after_on_load", 2)
                    | ("load_nif", 2)
                    | ("delete_module", 1)
                    | ("call_on_load_function", 1)
                    | ("list_to_existing_atom", 1)
                    | ("binary_to_atom", 2)
                    | ("binary_to_existing_atom", 2)
                    | ("system_info", 1)
                    | ("memory", 0)
                    | ("memory", 1)
                    | ("statistics", 1)
                    | ("match_spec_test", 3)
                    | ("halt", 0)
                    | ("halt", 1)
                    | ("halt", 2)
            )
        }
        "records" => matches!((func_name, arity), ("get_definition", 2)),
        _ => false,
    }
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Project canonical launch arguments in the original boot init relay, or
    /// directly for a host without that owner. Public queries otherwise use
    /// the loaded OTP wrapper and its original request/reply mailbox protocol.
    pub(crate) fn try_intercept_init(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let private_query = match (module_name, func_name, arity) {
            ("dreamvm_user_io", "project_init_argument", 1) => {
                Some(("get_argument", "project_init_argument"))
            }
            ("dreamvm_user_io", "project_init_arguments", 0) => {
                Some(("get_arguments", "project_init_arguments"))
            }
            ("dreamvm_user_io", "project_plain_init_arguments", 0) => {
                Some(("get_plain_arguments", "project_plain_init_arguments"))
            }
            _ => None,
        };
        if module_name != "init" && private_query.is_none() {
            return None;
        }
        let query_name = private_query.map_or(func_name, |(query, _)| query);
        if matches!(
            (query_name, arity),
            ("get_argument", 1) | ("get_arguments", 0) | ("get_plain_arguments", 0)
        ) {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if query_name == "get_argument"
                && self
                    .process
                    .selected_init_get_argument_request_retained(site, is_tail, &owner.0)
            {
                return Some(
                    self.process
                        .prepare_selected_init_get_argument(
                            site,
                            is_tail,
                            owner,
                            InitGetArgumentAnswer::Error,
                        )
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            // An already admitted direct answer retains its original receipt,
            // even if init registration changes before result publication.
            if self
                .process
                .selected_compatibility_build_request_retained(site, is_tail, &owner.0)
            {
                return Some(
                    self.process
                        .replay_selected_compatibility_build(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            {
                let context = self.proc_ctx.as_deref()?;
                let init = AtomIndex::pack(erly_symbols::Atom::known("init"), 0, 0);
                let registered = context.services.whereis_name(&init);
                if let Some((_, private_function)) = private_query {
                    let qualified = context.current_process.as_ref().is_some_and(|current| {
                        context.services.identity_domain().init_process_pid() == *current.pid
                    });
                    if !qualified {
                        return Some(Err(self
                            .process
                            .request_bif_badarg_materialization(
                                "dreamvm_user_io",
                                private_function,
                                arity as usize,
                            )
                            .unwrap_or_else(
                                InterpError::ResidentExceptionMaterializationFailed,
                            )));
                    }
                } else if registered.is_some() {
                    // The loaded OTP wrapper sends its real request to this
                    // owner. Suspension and mailbox order remain observable.
                    return None;
                }
            }
        }

        {
            if func_name == "notify_when_started" && arity == 1 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                let context = self.proc_ctx.as_deref()?;
                let gate = Arc::clone(context.init_started_gate);
                // Preserve any already admitted notification across allocation
                // and build retries before consulting the current composition.
                let retained = self
                    .process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .is_some_and(|holder| {
                        holder.resume_ip == self.process.ip
                            && holder.target == ResidentBifTarget::CompatibilityBuild
                            && holder.site == site
                            && holder.destination == Register::X(0)
                            && holder.fail == Label::NO_FAIL
                            && holder.tail == is_tail
                            && holder.owner.same_dispatch_owner(&owner)
                            && holder.arguments.len() == 1
                            && (holder.init_notification.is_some()
                                || holder.compatibility_build.is_some())
                    });
                if !retained && gate.uses_relay_notifications() {
                    // The loaded OTP request keeps the authored target intact;
                    // the original init owner decides reply and subscription.
                    return None;
                }
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                let mut arguments = Vec::new();
                if arguments.try_reserve_exact(1).is_err() {
                    return Some(Err(ResidentStatelessBifFailure::HolderAllocation.into()));
                }
                arguments.push(self.process.x_regs[0]);
                let result = self.process.reserve_resident_stateless_bif(
                    ResidentBifTarget::CompatibilityBuild,
                    site,
                    Register::X(0),
                    Label::NO_FAIL,
                    is_tail,
                    owner,
                    arguments,
                    Vec::new(),
                    Vec::new(),
                    None,
                );
                if matches!(
                    &result,
                    Err(InterpError::StatelessBifDispatchRequested { .. })
                ) {
                    let holder = self
                        .process
                        .gates
                        .resident_stateless_bif_mut()
                        .as_mut()
                        .expect("notification request retains its original argument");
                    if holder.init_notification.is_none() && holder.compatibility_build.is_none() {
                        holder.init_notification = Some(ResidentInitNotification {
                            gate,
                            detach: None,
                            source: None,
                        });
                    }
                }
                return Some(result.and_then(|()| self.finish_resident_stateless_bif_replay()));
            }
            if func_name == "code_path_choice" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                // init.erl accepts only one occurrence with one exact value.
                let relaxed = self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.init_args.map(Arc::as_ref))
                    .and_then(|args| args.get("code_path_choice"))
                    .is_some_and(|occurrences| {
                        occurrences.len() == 1 && occurrences[0].as_slice() == ["relaxed"]
                    });
                let answer =
                    ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known(if relaxed {
                        "relaxed"
                    } else {
                        "strict"
                    }));
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if func_name == "fetch_loaded" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                let server = Arc::clone(self.proc_ctx.as_deref()?.code_server.as_ref()?);
                let answer = ResidentCompatibilityBuildAnswer::FetchLoaded(Arc::new(
                    selected_init_loaded::FetchLoaded::new(server),
                ));
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if matches!(
                (func_name, arity),
                ("get_configfd", 1) | ("set_configfd", 2)
            ) {
                let ctx = self.proc_ctx.as_deref()?;
                let Some(init) = ctx.init_args.cloned() else {
                    return Some(Err(ResidentStatelessBifFailure::ForeignOperand.into()));
                };
                let domain = ctx.services.identity_domain().clone();
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                return Some(
                    self.process
                        .prepare_selected_init_config_fd(
                            site,
                            is_tail,
                            self.cur_module.owner().dispatch_borrow(),
                            init,
                            domain,
                            func_name == "set_configfd",
                        )
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if func_name == "script_id" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                let identity = self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.init_args.map(Arc::as_ref))
                    .and_then(|args| args.script_id.as_ref())
                    .map(Arc::clone);
                let answer = ResidentCompatibilityBuildAnswer::ScriptId(identity);
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if func_name == "script_name" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                let Some(script_name) = self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.init_args.map(Arc::as_ref))
                    .and_then(InitArgs::script_name)
                else {
                    return Some(Err(ResidentStatelessBifFailure::Dispatch.into()));
                };
                let answer = ResidentCompatibilityBuildAnswer::Charlist(script_name.to_owned());
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if query_name == "get_plain_arguments" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                // The private relay reply keeps the original binary-string
                // protocol; the public bare fallback returns final charlists.
                let arguments: Arc<[String]> = self
                    .proc_ctx
                    .as_deref()?
                    .init_args
                    .map(Arc::as_ref)
                    .map_or_else(
                        || Arc::from([]),
                        |args| Arc::from(args.plain_arguments.clone()),
                    );
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(
                            site,
                            is_tail,
                            owner,
                            if private_query.is_some() {
                                ResidentCompatibilityBuildAnswer::InitPlainArguments(arguments)
                            } else {
                                ResidentCompatibilityBuildAnswer::StringList(arguments)
                            },
                        )
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if query_name == "get_arguments" && arity == 0 {
                let site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
                let entries = {
                    let ctx = self.proc_ctx.as_deref()?;
                    let root = ctx
                        .code_path
                        .as_deref()
                        .map(|path| {
                            path.read()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                        })
                        .as_deref()
                        .and_then(derive_otp_root_from_code_path);
                    let explicit_root = ctx
                        .init_args
                        .map(Arc::as_ref)
                        .and_then(InitArgs::installation_root)
                        .or_else(|| {
                            ctx.init_args
                                .as_deref()
                                .and_then(|args| args.get("root"))
                                .and_then(|occs| occs.last())
                                .and_then(|occ| occ.first())
                                .map(|s| s.as_str())
                                .filter(|s| !s.is_empty())
                        })
                        .or(root.as_deref());
                    init_get_arguments_entries(explicit_root, ctx.init_args.map(Arc::as_ref))
                };
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(
                    self.process
                        .prepare_selected_compatibility_build(
                            site,
                            is_tail,
                            owner,
                            ResidentCompatibilityBuildAnswer::InitGetArguments(entries),
                        )
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            if query_name != "get_argument" || arity != 1 {
                return None;
            }
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self
                .process
                .selected_init_get_argument_replay_ready(site, is_tail, &owner.0)
            {
                return Some(
                    self.process
                        .replay_selected_init_get_argument(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            let answer = {
                let ctx = self.proc_ctx.as_deref()?;
                let terms = ctx.term_context?;
                let flag =
                    with_selected_resident_term(terms, *self.process.x_regs.first()?, |value| {
                        value.as_atom().map_err(|_| ())
                    })
                    .ok()?;
                if flag.is_none() && private_query.is_none() {
                    return None;
                }
                let root = ctx
                    .code_path
                    .as_deref()
                    .map(|path| {
                        path.read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                    })
                    .as_deref()
                    .and_then(derive_otp_root_from_code_path);
                flag.map_or(InitGetArgumentAnswer::Error, |flag| {
                    resolve_init_get_argument_answer(
                        flag.as_str(),
                        root.as_deref(),
                        ctx.init_args.map(Arc::as_ref),
                    )
                })
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            Some(
                self.process
                    .prepare_selected_init_get_argument(site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            )
        }
    }

    /// Try the `net_kernel:*` intercept (#87).
    ///
    /// DREAM has no `net_kernel` gen_server on non-distributed nodes.  Any
    /// call that falls through to `net_kernel.beam` would attempt a
    /// `gen_server:call` to the (unregistered) `net_kernel` atom, block
    /// on a `receive`, and deadlock the scheduler thread.
    ///
    /// Currently intercepts: `longnames/0`, `dflag_unicode_io/1`.  All other
    /// `net_kernel:*` calls return `None` (fall through to autoload + undef)
    /// so missing coverage is loud rather than silent.
    pub(crate) fn try_intercept_net_kernel(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "net_kernel" {
            return None;
        }
        if func_name == "stop" && arity == 0 {
            if dreamvm_bif_erlang::vm_registries::current_vm().is_some_and(|vm| {
                dreamvm_bif_erlang::lifecycle::dynamic_distribution_stop_allowed(&vm)
            }) {
                return None;
            }
            return Some(self.try_net_kernel_stop(func_name, dest_arity, is_tail));
        }
        let init_args = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.init_args.map(Arc::as_ref));
        let result = dispatch_net_kernel(func_name, arity, init_args)?;
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);

        {
            let ctx = self
                .proc_ctx
                .as_deref()
                .expect("selected net-kernel dispatch retains process context");
            let terms = ctx
                .term_context
                .expect("selected net-kernel dispatch retains term context");
            let result = match ctx.atom_table.intern(result.as_str()) {
                Ok(result) => result,
                Err(_) => {
                    return Some(Err(self
                        .process
                        .request_system_limit_materialization()
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let result = terms
                .atom_word(&result)
                .expect("the exact process term context retains admitted atoms");
            self.process.x_regs[0] = result;
            Some(if is_tail {
                self.tail_return_step()
            } else {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            })
        }
    }

    fn try_net_kernel_stop(
        &mut self,
        func_name: &str,
        dest_arity: u32,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_net_kernel_result_replay_ready(site, is_tail, &owner)
        {
            trace_call_ext_intercept(is_tail, "net_kernel", func_name, dest_arity);
            return self
                .process
                .replay_selected_net_kernel_result(site, is_tail, owner)
                .and_then(|()| self.finish_resident_stateless_bif_replay());
        }

        let answer = match dreamvm_bif_erlang::vm_registries::current_vm() {
            None => Some(NetKernelResultAnswer::Error(erly_symbols::Atom::known(
                "not_found",
            ))),
            Some(vm) if !dreamvm_bif_erlang::lifecycle::dynamic_distribution_stop_allowed(&vm) => {
                Some(NetKernelResultAnswer::Error(erly_symbols::Atom::known(
                    if vm.is_alive.load(std::sync::atomic::Ordering::Acquire) {
                        "not_allowed"
                    } else {
                        "not_found"
                    },
                )))
            }
            Some(_) => unreachable!("dynamic stop follows its loaded supervisor wrapper"),
        };
        trace_call_ext_intercept(is_tail, "net_kernel", func_name, dest_arity);
        self.process
            .prepare_selected_net_kernel_result(
                site,
                is_tail,
                owner,
                answer.expect("all synchronous stop paths select one answer"),
            )
            .and_then(|()| self.finish_resident_stateless_bif_replay())
    }

    /// Try the `erl_prim_loader:*` intercept (iter 34). The OTP module sends
    /// requests to the named `erl_prim_loader` process spawned during
    /// emulator startup; DREAM doesn't run that process, so calls would
    /// hang. The intercept resolves the small subset code_server's init
    /// sequence touches against DREAM's own code_path + file primitives.
    /// Intercept `file:*` / `prim_file:*` reads, metadata queries, and
    /// directory listings that target a virtual embedded path, serving them
    /// from the in-memory blob.
    /// Returns `None` for any non-embedded path so the call falls through to
    /// the normal on-disk `file`/`prim_file` surface.
    ///
    /// Without this, a header read via `-include_lib("kernel/include/file.hrl")`
    /// (epp resolves it to `<embedded_root>/lib/kernel-VSN/include/file.hrl` and
    /// `file:open`s it) or a `priv/` data file read hits the on-disk `file`/
    /// `prim_file` surface for a path that does not exist, failing `enoent`.
    /// The same applies to applications which discover `priv/` resources with
    /// `file:list_dir/1`. The escript/`erl_prim_loader` path is handled
    /// separately in `dispatch_erl_prim_loader`; this covers the `file` and
    /// `prim_file` modules application code, epp, and filelib use.
    ///
    /// Supported shapes:
    ///   - `read_file/1`: whole-file read -- served directly as `{ok, Binary}`.
    ///   - `list_dir/1` and `list_dir_all/1`: immediate children -- served as
    ///     `{ok, [Charlist]}`. Embedded archive names are normalized UTF-8, so
    ///     the two OTP variants have identical results here.
    ///   - `read_file_info/1,2` and `read_link_info/1,2`: exact archive size,
    ///     entry type, and mode in an OTP `#file_info{}` shape. Bundles contain
    ///     no symlinks, so stat and lstat agree. The immutable archive reports
    ///     read access, leaves unavailable timestamps undefined, and uses zero
    ///     for host filesystem identity fields.
    ///   - `open/2` (read mode): epp opens an include header *non-raw* and then
    ///     drives the result with `io:request`, which needs a real
    ///     `file_io_server` device pid (not a raw `#file_descriptor{}`). Rather
    ///     than re-implement the device over in-memory bytes, the embedded bytes
    ///     are materialised to a temp file and `x_regs[0]` is rewritten to that
    ///     temp path; the call then falls through (`None`) to the normal
    ///     on-disk open, which spins up the device exactly as for a real file.
    ///     The temp files live with this VM's code path. A cloned code-path
    ///     handle shares them; an independent VM gets its own lazy temp root.
    pub(crate) fn try_intercept_embedded_file(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "file" && module_name != "prim_file" {
            return None;
        }
        let is_read_file = func_name == "read_file" && arity == 1;
        let is_read_file_info =
            matches!(func_name, "read_file_info" | "read_link_info") && matches!(arity, 1 | 2);
        let is_list_dir = matches!(func_name, "list_dir" | "list_dir_all") && arity == 1;
        if !is_read_file && !is_read_file_info && !is_list_dir {
            return None;
        }

        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
        {
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .replay_selected_compatibility_build(site, is_tail, owner)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        let terms = self.proc_ctx.as_deref()?.term_context?;
        let path = decode_selected_term_string(terms, self.process.x_regs[0]).ok()?;
        let virtual_path = std::path::Path::new(&path);
        let time_option = if is_read_file_info && arity == 2 {
            decode_selected_virtual_file_time_option(terms, self.process.x_regs[1])
        } else {
            SelectedVirtualFileTimeOption::Valid
        };
        if time_option == SelectedVirtualFileTimeOption::Malformed {
            return None;
        }

        let answer = {
            let code_path = self.proc_ctx.as_ref()?.code_path.as_deref()?.read().ok()?;
            if !code_path.embedded_owns(virtual_path) {
                return None;
            }
            // Only a qualified embedded path prepares this host-owned recipe.
            // The original compatibility cohort owns its prebody stop before
            // constructing any process term, as with the other file providers.
            if is_list_dir {
                let metadata = code_path.embedded_metadata(virtual_path);
                let missing_reason = if metadata.is_some_and(|info| {
                    info.file_type == dreamvm_code_server::EmbeddedFileType::Regular
                }) {
                    erly_symbols::Atom::known("enotdir")
                } else {
                    erly_symbols::Atom::known("enoent")
                };
                ResidentCompatibilityBuildAnswer::Directory {
                    names: code_path
                        .embedded_list_dir(virtual_path)
                        .map(Arc::<[String]>::from),
                    missing_reason,
                }
            } else if is_read_file_info {
                ResidentCompatibilityBuildAnswer::VirtualFileInfo {
                    info: code_path
                        .embedded_metadata(virtual_path)
                        .map(embedded_virtual_file_info),
                    bare_error: false,
                    invalid_time: time_option == SelectedVirtualFileTimeOption::Badarg,
                }
            } else {
                ResidentCompatibilityBuildAnswer::FileBytes(
                    code_path.embedded_read_file(virtual_path).map(Arc::new),
                )
            }
        };
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
        Some(
            self.process
                .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    pub(crate) fn try_intercept_erl_prim_loader(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erl_prim_loader" {
            return None;
        }
        // get_file/1 needs the ordered loader-path snapshot and a worker that
        // can try host and virtual candidates in one OTP-ordered transaction.
        // Its selected process BIF owns that continuation below.
        if func_name == "get_file" && arity == 1 {
            return None;
        }
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
        {
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .replay_selected_compatibility_build(site, is_tail, owner)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        let terms = self.proc_ctx.as_deref()?.term_context?;
        let path = if arity == 1 {
            decode_selected_term_string(terms, self.process.x_regs[0]).ok()
        } else {
            None
        };
        let answer = match (func_name, arity) {
            ("get_path", 0) => {
                let paths = self
                    .proc_ctx
                    .as_ref()?
                    .code_path
                    .as_deref()
                    .and_then(|code_path| code_path.read().ok())
                    .map(|code_path| {
                        code_path
                            .get_path()
                            .iter()
                            .map(|path| path.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Some(ResidentCompatibilityBuildAnswer::OkStringList(Arc::<
                    [String],
                >::from(
                    paths
                )))
            }
            ("read_file", 1) => {
                let path = path.as_deref()?;
                let virtual_path = std::path::Path::new(path);
                let bytes = self
                    .proc_ctx
                    .as_ref()?
                    .code_path
                    .as_deref()
                    .and_then(|code_path| code_path.read().ok())
                    .and_then(|code_path| {
                        code_path
                            .read_file_from_primary_archive(virtual_path)
                            .or_else(|| code_path.embedded_read_file(virtual_path))
                    });
                bytes
                    .map(|bytes| ResidentCompatibilityBuildAnswer::FileBytes(Some(Arc::new(bytes))))
            }
            ("list_dir", 1) => {
                let path = path.as_deref()?;
                let virtual_path = std::path::Path::new(path);
                let code_path = self
                    .proc_ctx
                    .as_ref()?
                    .code_path
                    .as_deref()
                    .and_then(|code_path| code_path.read().ok());
                code_path
                    .filter(|code_path| {
                        code_path.embedded_owns(virtual_path)
                            || code_path
                                .primary_archive_path()
                                .is_some_and(|archive| virtual_path.starts_with(archive))
                    })
                    .and_then(|code_path| code_path.loader_virtual_list_dir(virtual_path))
                    .map(|names| {
                        ResidentCompatibilityBuildAnswer::LoaderStringList(
                            names.map(Arc::<[String]>::from),
                        )
                    })
            }
            ("read_file_info", 1) => {
                let path = path.as_deref()?;
                let virtual_path = std::path::Path::new(path);
                let code_path = self
                    .proc_ctx
                    .as_ref()?
                    .code_path
                    .as_deref()
                    .and_then(|code_path| code_path.read().ok());
                code_path
                    .filter(|code_path| code_path.embedded_owns(virtual_path))
                    .map(
                        |code_path| ResidentCompatibilityBuildAnswer::VirtualFileInfo {
                            info: code_path
                                .embedded_metadata(virtual_path)
                                .map(embedded_virtual_file_info),
                            bare_error: true,
                            invalid_time: false,
                        },
                    )
            }
            ("set_primary_archive", 4) => {
                let file = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    if value.atom_name_is("undefined").map_err(|_| ())? {
                        Ok(None)
                    } else {
                        Err(())
                    }
                })
                .ok()
                .or_else(|| {
                    decode_selected_term_string(terms, self.process.x_regs[0])
                        .ok()
                        .map(Some)
                })?;
                let archive = if file.is_some() {
                    Some(
                        with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                            value.as_binary_bytes().map_err(|_| ())?.ok_or(())
                        })
                        .ok()?,
                    )
                } else {
                    None
                };
                let code_path = Arc::clone(self.proc_ctx.as_ref()?.code_path?);
                let mut replacement = code_path
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(file) = file {
                    replacement.set_primary_archive(std::path::PathBuf::from(file), archive?);
                } else {
                    replacement.clear_primary_archive();
                }
                let paths = Arc::<[String]>::from(replacement.enumerate_archive_ebin_dirs());
                Some(ResidentCompatibilityBuildAnswer::PrimaryArchive {
                    paths,
                    code_path,
                    replacement: Some(replacement),
                })
            }
            ("set_path", 1) => Some(ResidentCompatibilityBuildAnswer::Atom(
                erly_symbols::Atom::known("ok"),
            )),
            _ => None,
        };
        if let Some(answer) = answer {
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        let bif = self.bif_table.lookup(module_name, func_name, arity)?;
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
        Some(
            self.process
                .prepare_resident_stateless_bif_x_prefix(
                    bif,
                    site,
                    Register::X(0),
                    Label::NO_FAIL,
                    is_tail,
                    owner,
                    arity as usize,
                )
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    pub(crate) fn try_intercept_inet_gethost_native(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "inet_gethost_native" {
            return None;
        }
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
        {
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .replay_selected_compatibility_build(site, is_tail, owner)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if func_name == "control" && arity == 1 {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let valid = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                if value.atom_name_is("soft_restart").unwrap_or(false) {
                    return Ok(true);
                }
                let control_pair = value
                    .with_tuple(|tuple| {
                        if tuple.arity() != 2 {
                            return false;
                        }
                        let is_debug = tuple
                            .with_element(0, |tag| tag.atom_name_is("debug_level").unwrap_or(false))
                            .unwrap_or(false);
                        let is_int = tuple
                            .with_element(1, |lvl| {
                                matches!(
                                    lvl.as_number(),
                                    Ok(Some(
                                        dreamvm_term::RegionSetNumber::Small(_)
                                            | dreamvm_term::RegionSetNumber::BigInt(_)
                                    ))
                                )
                            })
                            .unwrap_or(false);
                        is_debug && is_int
                    })
                    .ok()
                    .flatten()
                    .unwrap_or(false);
                if control_pair {
                    return Ok(true);
                }
                Ok(false)
            })
            .unwrap_or(false);

            let answer = if valid {
                ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known("ok"))
            } else {
                ResidentCompatibilityBuildAnswer::Tuple2Atoms(
                    erly_symbols::Atom::known("error"),
                    erly_symbols::Atom::known("formerr"),
                )
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_compatibility_build(site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if func_name == "gethostbyaddr" && arity == 1 {
            let bif = self.bif_table.lookup("inet", "gethostbyaddr", 1)?;
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_resident_stateless_bif_x_prefix(
                        bif,
                        site,
                        Register::X(0),
                        Label::NO_FAIL,
                        is_tail,
                        owner,
                        1,
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if func_name == "gethostbyname" && (arity == 1 || arity == 2) {
            let bif = self.bif_table.lookup("inet", "gethostbyname_tm", 3)?;
            let proof = dreamvm_term::execution_word_proof();
            if arity == 1 {
                let inet_idx = dreamvm_term::atom_registry::intern("inet").index();
                let inet_word = proof.atom(inet_idx).ok()?;
                self.process.x_regs[1] = inet_word;
            }
            let false_idx = dreamvm_term::atom_registry::intern("false").index();
            let false_word = proof.atom(false_idx).ok()?;
            self.process.x_regs[2] = false_word;

            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_resident_stateless_bif_x_prefix(
                        bif,
                        site,
                        Register::X(0),
                        Label::NO_FAIL,
                        is_tail,
                        owner,
                        3,
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        None
    }

    /// Refresh `os_mon`'s VM-local configuration before selected native
    /// callback dispatch.
    ///
    /// The selected static-BIF path already owns argument admission, result
    /// installation, trap settlement, and exception materialization. Returning
    /// `None` here deliberately lets that resident transaction serve every
    /// registered callback while retaining the one interpreter-side effect
    /// required by `os_mon:init/1`.
    pub(crate) fn try_intercept_os_mon(
        &mut self,
        module_name: &str,
        func_name: &str,
        _dest_arity: u32,
        arity: u32,
        _is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if !dreamvm_bif_os_mon::OS_MON_MODULES.contains(&module_name) {
            return None;
        }
        if module_name == "os_mon" && func_name == "init" && arity == 1 {
            self.refresh_os_mon_config(true);
        }
        None
    }

    fn refresh_os_mon_config(&self, running: bool) {
        let env = self.proc_ctx.as_ref().and_then(|ctx| {
            let registry = ctx.resident_ets_registry?;
            let caller = &self.process.pid;
            let get =
                |key: &'static str| selected_application_env_value(registry, caller, "os_mon", key);
            Some(dreamvm_bif_os_mon::OsMonitorEnv {
                start_cpu_sup: get("start_cpu_sup"),
                start_memsup: get("start_memsup"),
                start_disksup: get("start_disksup"),
                memory_check_interval: get("memory_check_interval"),
                memsup_helper_timeout: get("memsup_helper_timeout"),
                system_memory_high_watermark: get("system_memory_high_watermark"),
                process_memory_high_watermark: get("process_memory_high_watermark"),
                memsup_system_only: get("memsup_system_only"),
                disk_space_check_interval: get("disk_space_check_interval"),
                disk_almost_full_threshold: get("disk_almost_full_threshold"),
            })
        });
        let config = dreamvm_bif_os_mon::config_from_env(env.unwrap_or_default());
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            if running {
                state.start_config(config);
            } else {
                state.cache_stopped_config(config);
            }
        });
    }

    pub(crate) fn try_intercept_file(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "file" {
            return None;
        }
        if matches!(
            (func_name, arity),
            ("read_file", 1) | ("read_file_info" | "read_link_info", 1 | 2)
        ) {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let atom_name = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())
            })
            .ok()?;
            if atom_name.is_some() {
                // file.erl:file_name/1 expands an atom before calling
                // prim_file. Keep that public normalization in BEAM code.
                return None;
            }
        }
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };

        if func_name == "list_dir" && arity == 1 {
            let selected = {
                let ctx = self.proc_ctx.as_deref()?;
                let index = ctx.process_bif_table.lookup("prim_file", "list_dir", 1)?;
                ctx.process_bif_table.selected_index(index)?
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(self.dispatch_direct_process_bif_x_prefix(
                selected,
                site,
                Register::X(0),
                Label::NO_FAIL,
                is_tail,
                self.cur_module.owner().dispatch_borrow(),
                1,
                None,
            ));
        }

        let (target_module, target_function) = match (func_name, arity) {
            ("read_file", 1)
            | ("read_file_info", 1 | 2)
            | ("read_link_info", 1 | 2)
            | ("list_dir_all", 1)
            | ("get_cwd", 0)
            | ("set_cwd", 1)
            | ("read_link", 1)
            | ("read_link_all", 1)
            | ("write_file_info", 2 | 3)
            | ("delete", 1)
            | ("rename", 2)
            | ("make_dir", 1)
            | ("del_dir", 1)
            | ("make_link", 2)
            | ("make_symlink", 2) => ("prim_file", func_name),
            ("write_file", 2 | 3) => ("file", func_name),
            _ => return None,
        };
        let bif = self
            .bif_table
            .lookup(target_module, target_function, arity)?;
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
        Some(
            self.process
                .prepare_resident_stateless_bif_x_prefix(
                    bif,
                    site,
                    Register::X(0),
                    Label::NO_FAIL,
                    is_tail,
                    self.cur_module.owner().dispatch_borrow(),
                    arity as usize,
                )
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    /// Intercept `application_controller:get_env/2,3` -- return `undefined`
    /// (for /2) or `Default` (for /3) when `ac_tab` does not exist.
    ///
    /// OTP's `application_controller:get_env/2,3` calls
    /// `ets:lookup_element(ac_tab, {env, App, Key}, 2, NotFound)`.
    /// When `ac_tab` has not been created (no AC boot, e.g. probes that call
    /// CT modules directly), `ets:lookup_element` raises `{error, badarg}`.
    ///
    /// This intercept returns the OTP-canonical "not found" values without
    /// touching ETS, matching the semantics when the application is not loaded
    /// or started. When `ac_tab` IS registered, `None` falls through to
    /// `application_controller.beam` which uses the real ETS table.
    ///
    /// OTP source: `lib/kernel/src/application_controller.erl:353-366`.
    pub(crate) fn try_intercept_application_controller(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "application_controller" {
            return None;
        }
        if !matches!((func_name, arity), ("get_env", 2 | 3)) {
            return None;
        }
        // Only intercept when ac_tab is NOT registered. When it is registered,
        // fall through to application_controller.beam for the real ETS lookup.

        let ac_tab_absent = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.resident_ets_registry)
            .is_none_or(|ets| {
                matches!(
                    ets.resolve_name(&erly_symbols::Atom::known("ac_tab")),
                    dreamvm_ets::ResidentEtsTableLookup::Missing
                )
            });
        if !ac_tab_absent {
            return None;
        }
        let result: ProcessWord = match (func_name, arity) {
            // application_controller:get_env(App, Key) -> undefined | {ok, Val}
            // Returns `undefined` when ac_tab is absent (app not loaded/started).
            ("get_env", 2) => {
                let ctx = self
                    .proc_ctx
                    .as_deref()
                    .expect("selected application-controller dispatch retains process context");
                let terms = ctx
                    .term_context
                    .expect("selected application-controller dispatch retains term context");
                let undefined = ctx
                    .atom_table
                    .existing("undefined")
                    .expect("the VM atom table retains the get_env result atom");
                terms
                    .atom_word(&undefined)
                    .expect("the exact process term context retains admitted atoms")
            }
            // application_controller:get_env(App, Key, Default) -> Default | Val
            // Returns `Default` when ac_tab is absent.
            ("get_env", 3) => self.process.x_regs[2],
            _ => return None,
        };
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);

        {
            self.process.x_regs[0] = result;
            Some(if is_tail {
                self.tail_return_step()
            } else {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            })
        }
    }

    /// Intercept `heart:set_cmd/1`, `heart:get_cmd/0`, `heart:clear_cmd/0`.
    ///
    /// DREAM withholds `-heart` from `init_args` (`dreamvm-cli`'s
    /// `-heart` stub handling, `daemon_cmd.rs`): `heart:check_start_heart/0`
    /// throws `no_heart` and the `heart` process never registers. Real OTP's
    /// `heart:set_cmd/1` (`lib/kernel/src/heart.erl:211`) is `?MODULE !
    /// {self(), set_cmd, Cmd}, wait()` -- sending to the unregistered `heart`
    /// atom raises `badarg`. Both restart flavours in
    /// `release_handler.erl::do_install_release/3` route through
    /// `prepare_restart_new_emulator/6` -> `heart:set_cmd/1` (the up-front
    /// `restart_new_emulator` branch at `:1724` AND the plain
    /// `restart_emulator` branch at `:1754`), so without this intercept
    /// EVERY relup that reaches a restart instruction crashes with a raw
    /// `badarg` instead of DREAM's decided, documented behaviour
    /// (`docs/design/distribution/cluster-atomic-load.md` section 3): clean halt for
    /// `restart_emulator`, `{error, no_erts_upgrade_path}` for
    /// `restart_new_emulator` (the latter via
    /// [`Self::try_intercept_release_handler_install`], which fails loud
    /// before this point is ever reached). Since DREAM never runs a heart
    /// watchdog, "remember this reboot command" is inherently a no-op --
    /// answering `ok` (heart:set_cmd's own success shape) is honest, not a
    /// stub: there is no heart process whose command could meaningfully be
    /// set, read, or cleared.
    pub(crate) fn try_intercept_heart(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "heart" {
            return None;
        }

        if !matches!(
            (func_name, arity),
            ("set_cmd", 1) | ("clear_cmd", 0) | ("get_cmd", 0)
        ) {
            return None;
        }

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self
                .process
                .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
            {
                trace_call_ext_intercept(is_tail, module_name, func_name, arity);
                return Some(
                    self.process
                        .replay_selected_compatibility_build(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
        }
        // A node started with `-heart` runs the real `heart.erl` and a real
        // watchdog. Its `set_cmd`/`get_cmd`/`clear_cmd` must reach that
        // process, whose command the watchdog actually uses; intercepting
        // them would answer `ok` while the watchdog kept the old command.
        // The no-op below is only for a node with no heart at all.
        if let Some(ctx) = self.proc_ctx.as_ref()
            && ctx
                .atom_table
                .intern("heart")
                .ok()
                .and_then(|name| ctx.services.whereis_name(&name))
                .is_some()
        {
            return None;
        }
        trace_call_ext_intercept(is_tail, module_name, func_name, arity);

        let selected_answer = match (func_name, arity) {
            ("set_cmd", 1) | ("clear_cmd", 0) => {
                ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known("ok"))
            }
            ("get_cmd", 0) => {
                ResidentCompatibilityBuildAnswer::TupleAtomNil(erly_symbols::Atom::known("ok"))
            }
            _ => unreachable!(),
        };

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            Some(
                self.process
                    .prepare_selected_compatibility_build(
                        site,
                        is_tail,
                        self.cur_module.owner().dispatch_borrow(),
                        selected_answer,
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            )
        }
    }

    pub(crate) fn try_intercept_release_handler_install(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "release_handler"
            || func_name != "install_release"
            || !(arity == 1 || arity == 2)
        {
            return None;
        }

        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_release_install_mismatch_replay_ready(site, is_tail, &owner)
        {
            trace_call_ext_intercept(is_tail, module_name, func_name, arity);
            return Some(
                self.process
                    .prepare_selected_release_install_mismatch(site, is_tail, owner)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if self.process.pending_release_install_check {
            self.process.pending_release_install_check = false;
            let completion = self.process.x_regs[0];
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let tuple_is_complete = with_selected_resident_term(terms, completion, |value| {
                value
                    .tuple_arity()
                    .map(|arity| arity == Some(3))
                    .map_err(|_| ())
            })
            .ok()?;
            if tuple_is_complete {
                let mut marker = self.process.nil_word;
                let mut decision = self.process.nil_word;
                let mut original = self.process.nil_word;
                if terms
                    .project_tuple_element_into(completion, 0, &mut marker)
                    .ok()?
                    && terms
                        .project_tuple_element_into(completion, 1, &mut decision)
                        .ok()?
                    && terms
                        .project_tuple_element_into(completion, 2, &mut original)
                        .ok()?
                {
                    let marker_matches = with_selected_resident_term(terms, marker, |value| {
                        value
                            .atom_name_is(RELEASE_INSTALL_CHECK_MARKER)
                            .map_err(|_| ())
                    })
                    .ok()?;
                    let mismatch = with_selected_resident_term(terms, decision, |value| {
                        let decision = value.as_atom().map_err(|_| ())?.ok_or(())?;
                        Ok(decision.as_str() == RELEASE_INSTALL_MISMATCH)
                    })
                    .ok()?;
                    if marker_matches {
                        if !mismatch {
                            self.process
                                .write_process_word(Register::X(0), original)
                                .ok()?;
                            return None;
                        }
                        return Some(
                            self.process
                                .prepare_selected_release_install_mismatch(site, is_tail, owner)
                                .and_then(|()| self.finish_resident_stateless_bif_replay()),
                        );
                    }
                }
            }
        }

        let vsn = {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            decode_selected_term_string(terms, self.process.x_regs[0]).ok()?
        };
        let ctx = self.proc_ctx.as_deref()?;
        let path_arc = ctx.code_path;
        let root = {
            let path_guard = path_arc
                .as_deref()
                .map(|rw| rw.read().unwrap_or_else(std::sync::PoisonError::into_inner));
            resolve_dream_root(path_guard.as_deref(), ctx.init_args.map(Arc::as_ref))
        };
        let (service, caller) = self.proc_ctx.as_ref().and_then(|ctx| {
            let caller = ctx.resident_ops.current_pid()?.clone();
            Some((Arc::clone(ctx.code_service?), caller))
        })?;
        self.process.pending_release_install_check = true;
        let future = service.submit(
            caller,
            CodeServiceOperation::ReleaseInstallCheck {
                root: std::path::PathBuf::from(root),
                vsn,
            },
        );
        Some(Err(InterpError::Trapped {
            resume_ip: self.process.ip,
            future: DebugFuture(future),
        }))
    }

    /// A caller may install its stderr IO server before kernel startup.
    /// Preserve that registered owner; otherwise OTP starts its real stderr
    /// supervisor bridge before user_drv initializes the device options.
    pub(crate) fn try_intercept_standard_error(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "standard_error" || func_name != "start_link" || arity != 0 {
            return None;
        }
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if !self
            .process
            .selected_compatibility_build_request_retained(site, is_tail, &owner.0)
        {
            let context = self.proc_ctx.as_ref()?;
            let name = context.atom_table.intern("standard_error").ok()?;
            if !matches!(
                context.services.whereis_name(&name),
                Some(dreamvm_process::RegName::Pid(_))
            ) {
                return None;
            }
        }
        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            Some(
                if self
                    .process
                    .selected_compatibility_build_replay_ready(site, is_tail, &owner.0)
                {
                    self.process
                        .replay_selected_compatibility_build(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay())
                } else {
                    self.process
                        .prepare_selected_compatibility_build(
                            site,
                            is_tail,
                            owner,
                            ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known(
                                "ignore",
                            )),
                        )
                        .and_then(|()| self.finish_resident_stateless_bif_replay())
                },
            )
        }
    }

    pub(crate) fn try_intercept_selected_system_info_sequential_tracer(
        &mut self,
        site: DispatchSite,
        destination_arity: u32,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let tail = site.is_tail();
        let resident_site = if tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        if self
            .process
            .selected_system_info_sequential_tracer_replay_ready(
                resident_site,
                tail,
                &self.cur_module.owner().record,
            )
        {
            return Some(
                self.process
                    .replay_selected_system_info_sequential_tracer(
                        resident_site,
                        tail,
                        self.cur_module.owner().dispatch_borrow(),
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        let answer = {
            let ctx = self.proc_ctx.as_deref()?;
            let terms = ctx.term_context?;
            let key_matches =
                with_selected_resident_term(terms, *self.process.x_regs.first()?, |value| {
                    value.atom_name_is("sequential_tracer").map_err(|_| ())
                })
                .ok()?;
            if !key_matches {
                return None;
            }
            let vm = ctx.vm_registries?;
            match vm
                .system_seq_tracer
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
            {
                Some(pid) => SystemInfoSequentialTracerAnswer::Tracer(pid),
                None => SystemInfoSequentialTracerAnswer::False,
            }
        };
        trace_call_ext_intercept(tail, "erlang", "system_info", destination_arity);
        Some(
            self.process
                .prepare_selected_system_info_sequential_tracer(
                    resident_site,
                    tail,
                    self.cur_module.owner().dispatch_borrow(),
                    answer,
                )
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    pub(crate) fn try_intercept_selected_system_info_system_logger(
        &mut self,
        site: DispatchSite,
        destination_arity: u32,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let tail = site.is_tail();
        let resident_site = if tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        if self.process.selected_compatibility_build_replay_ready(
            resident_site,
            tail,
            &self.cur_module.owner().record,
        ) {
            return Some(
                self.process
                    .replay_selected_compatibility_build(
                        resident_site,
                        tail,
                        self.cur_module.owner().dispatch_borrow(),
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }
        let ctx = self.proc_ctx.as_deref()?;
        let terms = ctx.term_context?;
        let key_matches =
            with_selected_resident_term(terms, *self.process.x_regs.first()?, |value| {
                value.atom_name_is("system_logger").map_err(|_| ())
            })
            .ok()?;
        if !key_matches {
            return None;
        }
        let destination = ctx.vm_registries?.system_flags.system_logger_destination();
        trace_call_ext_intercept(tail, "erlang", "system_info", destination_arity);
        Some(
            self.process
                .prepare_selected_compatibility_build(
                    resident_site,
                    tail,
                    self.cur_module.owner().dispatch_borrow(),
                    ResidentCompatibilityBuildAnswer::SystemLogger(destination),
                )
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    pub(crate) fn try_intercept_selected_system_logger_swap(
        &mut self,
        site: DispatchSite,
        destination_arity: u32,
    ) -> Option<Result<DispatchStep, InterpError>> {
        use dreamvm_bif_erlang::vm_registries::SystemLoggerDestination;

        let tail = site.is_tail();
        let resident_site = if tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_system_logger_swap_replay_ready(resident_site, tail, &owner)
        {
            return Some(
                self.process
                    .reserve_resident_stateless_bif(
                        ResidentBifTarget::SystemLoggerSwap,
                        resident_site,
                        Register::X(0),
                        Label::NO_FAIL,
                        tail,
                        owner,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        None,
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }
        let ctx = self.proc_ctx.as_deref()?;
        let terms = ctx.term_context?;
        let key_matches =
            with_selected_resident_term(terms, *self.process.x_regs.first()?, |value| {
                value.atom_name_is("system_logger").map_err(|_| ())
            })
            .ok()?;
        if !key_matches {
            return None;
        }
        let vm = ctx.vm_registries?;
        let next = with_selected_resident_term(terms, *self.process.x_regs.get(1)?, |value| {
            if value.atom_name_is("logger").map_err(|_| ())? {
                return Ok(Some(SystemLoggerDestination::Registered));
            }
            if value.atom_name_is("undefined").map_err(|_| ())? {
                return Ok(Some(SystemLoggerDestination::Disabled));
            }
            let pid = value.with_pid(Clone::clone).map_err(|_| ())?;
            Ok(pid
                .filter(|pid| vm.system_flags.accepts_system_logger_pid(pid))
                .map(SystemLoggerDestination::Pid))
        });
        trace_call_ext_intercept(tail, "erlang", "system_flag", destination_arity);
        let next = match next {
            Ok(Some(next)) => next,
            Ok(None) => {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "system_flag", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            Err(()) => return Some(Err(ResidentStatelessBifFailure::Dispatch.into())),
        };
        Some(
            self.process
                .prepare_selected_system_logger_swap(resident_site, tail, owner, next)
                .and_then(|()| self.finish_resident_stateless_bif_replay()),
        )
    }

    /// Try the runtime `erlang:*` / `erts_internal:*` intercept (v0.5 Phase 2
    /// batch 2+5). Covers boot-path BIFs that need scheduler state the pure
    /// `#[bif]` surface cannot reach. `None` falls through to the pure
    /// `BifTable` so the bread-and-butter `erlang:*` BIFs registered via
    /// `#[bif]` continue to dispatch the same way.
    pub(crate) fn try_intercept_init_stop(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "dreamvm_user_io" {
            return None;
        }
        let (func_name, arity, reboot) = match (func_name, arity) {
            ("request_stop", 2) => ("request_stop", 2, false),
            ("request_reboot", 0) => ("request_reboot", 0, true),
            _ => return None,
        };
        let tail = site.is_tail();
        let resident_site = if tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .selected_compatibility_build_replay_ready(resident_site, tail, &owner.0)
        {
            return Some(
                self.process
                    .replay_selected_compatibility_build(resident_site, tail, owner)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }
        let context = self.proc_ctx.as_deref()?;
        let current = context.current_process.as_ref()?;
        let init = AtomIndex::pack(erly_symbols::Atom::known("init"), 0, 0);
        let qualified = matches!(context.services.whereis_name(&init),
            Some(dreamvm_process::RegName::Pid(ref pid)) if pid == current.pid);
        if !site.is_direct() || !qualified {
            return Some(Err(self
                .process
                .request_bif_badarg_materialization("dreamvm_user_io", func_name, arity)
                .unwrap_or_else(
                    InterpError::ResidentExceptionMaterializationFailed,
                )));
        }
        let terms = context.term_context?;
        let action = if reboot {
            // OTP init:do_stop(reboot, _) calls halt without stop_heart.
            // The existing runtime reboot sentinel preserves watchdog restart.
            dreamvm_bif_erlang::HaltAction::ExitCode(-1)
        } else {
            let action = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                Ok(selected_init_stop_action(value))
            });
            match action {
                Ok(Ok(action)) => action,
                Ok(Err(SelectedInitStopDecodeFailure::BadStatus)) => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("dreamvm_user_io", func_name, arity)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Ok(Err(SelectedInitStopDecodeFailure::Allocation)) => {
                    self.save_dispatch_module();
                    self.process.fcalls = 0;
                    return Some(Err(InterpError::Yielded {
                        resume_ip: self.process.ip,
                    }));
                }
                Ok(Err(SelectedInitStopDecodeFailure::Projection)) | Err(()) => {
                    return Some(Err(ResidentStatelessBifFailure::Dispatch.into()));
                }
            }
        };
        let heart = if reboot {
            None
        } else {
            let heart = with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                if value.atom_name_is("undefined").map_err(|_| ())? {
                    return Ok(Some(None));
                }
                let pid = value.with_pid(Clone::clone).map_err(|_| ())?;
                Ok(pid
                    .filter(|pid| {
                        pid.local_parts(context.services.identity_domain())
                            .is_some()
                    })
                    .map(Some))
            });
            match heart {
                Ok(Some(heart)) => heart,
                _ => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("dreamvm_user_io", func_name, arity)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            }
        };
        if current
            .pid
            .local_parts(context.services.identity_domain())
            .is_none()
        {
            return Some(Err(ResidentStatelessBifFailure::Dispatch.into()));
        }
        let heart_pair = if let Some(heart_pid) = heart {
            let recipe =
                match dreamvm_etf::SelectedEtfTermBuildRecipe::for_shutdown_exit(current.pid) {
                    Ok(recipe) => recipe,
                    Err(dreamvm_etf::SelectedEtfTermBuildRecipeFailure::Allocation) => {
                        self.save_dispatch_module();
                        self.process.fcalls = 0;
                        return Some(Err(InterpError::Yielded {
                            resume_ip: self.process.ip,
                        }));
                    }
                    Err(_) => return Some(Err(ResidentStatelessBifFailure::Dispatch.into())),
                };
            Some((heart_pid, recipe))
        } else {
            None
        };
        let prepared = self.process.prepare_selected_compatibility_build(
            resident_site,
            tail,
            owner,
            ResidentCompatibilityBuildAnswer::InitStop(Some(SelectedInitStopPublication {
                action,
                heart: heart_pair,
            })),
        );
        if matches!(
            prepared,
            Err(InterpError::StatelessBifDispatchFailed(
                ResidentStatelessBifFailure::HolderAllocation
            ))
        ) {
            self.save_dispatch_module();
            self.process.fcalls = 0;
            return Some(Err(InterpError::Yielded {
                resume_ip: self.process.ip,
            }));
        }
        Some(prepared.and_then(|()| self.finish_resident_stateless_bif_replay()))
    }
}

/// Scan a process's live frames for a continuation pointer into the old
/// instance of a module for `soft_purge` and `check_process_code`.
///
/// This is the DREAM analogue of OTP's `check_process_code`
/// (`beam_bif_load.c`): it answers "does this process hold a live
/// frame into `old`?" by walking the same continuation-pointer surface OTP's
/// `is_CP` loop walks. OTP compares each on-stack CP against the old module's
/// code area (`mod_start` / `mod_size`); DREAM has no flat code area, so the
/// generation-identity test is `Arc::ptr_eq` against the OLD-generation
/// activated generation the code server holds in `entry.old`. A frame that names
/// the same module but is a clone of the CURRENT generation's Arc is NOT a
/// match -- exactly OTP's "into the OLD instance" semantics (a process merely
/// running the current version, or linked/registered, does not count).
///
/// The CP surface scanned, mapped onto OTP's `check_process_code`:
/// - `cur_module` -- the running module the dispatch loop is executing
///   (OTP's `rp->i`, the current PC in `beam_bif_load.c`).
/// - `dispatch_module` -- the redirected execution target when a process was
///   re-pointed mid-call (also a live PC into that module).
/// - every `call_stack[i].return_module` -- the cross-module return addresses
///   (OTP's on-stack CPs: the `for (sp = rp->stop; ...)` loop, `:1180-1184`).
///   Intra-module frames carry `return_module == None` (the resume module is
///   the caller's `cur_module`, already covered) so they need no per-frame
///   comparison.
///
/// DREAM has no separate `ftrace` exception stackdump scan (OTP `:1191-1214`):
/// DREAM's caught stacktrace is a materialised BEAM term (`caught_stacktrace`),
/// not raw code pointers, so it holds no CP into the old instance to clear.
///
/// Result of one old-code live-frame scan.
///
/// `reductions` is the extra BIF work charge, before the active scheduling
/// policy's multiplier. OTP's `erts_check_process_code` charges one reduction
/// for the module lookup, one for the current instruction pointer, one for the
/// native-function surface, and one per 32 stack words before walking the
/// continuation pointers (`beam_bif_load.c::erts_check_process_code` and
/// `check_process_code`). DREAM has no native-function stack, so
/// `dispatch_module` occupies that fixed second probe. Its split Y/return
/// stacks contribute their logical word counts to the proportional term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCodeScan {
    /// Whether the process holds a live frame in the old module generation.
    pub has_live_frame: bool,
    /// Extra reductions charged for the scan itself.
    pub reductions: u32,
}

/// Scan a process for old-code frames and report the work charged by OTP.
pub fn scan_process_code(
    process: &ProcessImpl,
    current_ip_matches_old: bool,
    old: &dreamvm_code_server::OldCodeScanIdentity,
) -> ProcessCodeScan {
    // OTP starts at one for the module-table lookup, then adds one before the
    // current-PC probe. Callers use `process_code_lookup_reductions()` when no
    // old generation exists and this deeper scan is therefore unnecessary.
    if current_ip_matches_old {
        return ProcessCodeScan {
            has_live_frame: true,
            reductions: 2,
        };
    }
    // OTP's native-function-area probe is a fixed additional reduction. DREAM
    // has no NFunc stack; the redirected dispatch target is the corresponding
    // second live instruction-pointer surface.
    if let Some(dm) = process.dispatch_module.as_ref()
        && dm.references_scan_identity(old)
    {
        return ProcessCodeScan {
            has_live_frame: true,
            reductions: 3,
        };
    }
    let stack_reductions = u32::try_from(process.stack_words / 32).unwrap_or(u32::MAX);
    let has_live_frame = process.call_stack.iter().any(|frame| {
        frame
            .return_module
            .as_ref()
            .is_some_and(|owner| owner.references_scan_identity(old))
    }) || process
        .module_catch_stack
        .iter()
        .any(|owner| owner.references_scan_identity(old));
    ProcessCodeScan {
        has_live_frame,
        reductions: 3u32.saturating_add(stack_reductions),
    }
}
