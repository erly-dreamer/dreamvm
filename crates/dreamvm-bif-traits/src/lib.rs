//! `dreamvm-bif-traits` -- traits the `#[bif]` macro generates against.
//!
//! Decouples macro-generated wrapper code from any specific runtime
//! crate so `dreamvm-bif-erlang` (layer 6) can host BIFs decorated
//! with `#[bif]` without depending on `dreamvm-interp` (layer 7).
//! `dreamvm-interp::ProcessImpl<P>` impls these traits; the macro's
//! emitted wrapper takes `&mut Proc: BifProcess` and a policy
//! parameter `P: SchedulingPolicy`.
//!
//! Scope doc: `docs/crates/dreamvm-bif-traits.md`.

use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_symbols::Atom;

/// A per-Scheduler view of the loaded-module export table queried by
/// `erlang:function_exported/3`. Implemented by `dreamvm_bif_erlang::
/// ExportRegistry`; threaded through `ProcessTable` as `Arc<dyn
/// ExportLookup>` so the BIF body (which only sees `&mut ProcessTable`
/// via the `wants_process = true` shim) can answer cross-module export
/// queries without consulting a process-wide static.
///
/// Lives in `dreamvm-bif-traits` (layer 5) so `dreamvm-process` (layer 6)
/// can hold the trait object without depending on `dreamvm-bif-erlang`
/// (same layer; same-layer dep would forbid).
pub trait ExportLookup: Send + Sync {
    /// Return `true` when `(module, function, arity)` is exported by some
    /// currently-loaded module on this Scheduler. The keys are `Atom` (already
    /// interned, pointer-hashed) so lookup neither allocates nor walks a
    /// `String` byte-by-byte.
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool;

    /// Register a newly-loaded module's exports so subsequent
    /// `function_exported?/3` calls in the SAME scheduler slot see them.
    ///
    /// The slot-end path (`Scheduler::register_module`) is the
    /// canonical registration site, but it runs AFTER the current slot
    /// completes. The in-slot autoload path (`splice_and_track_loaded`)
    /// also calls this so an Elixir caller chain that does
    /// `Code.ensure_loaded?(Mod)` immediately followed by
    /// `function_exported?(Mod, :fn, arity)` -- a single-slot pattern
    /// from `Phoenix.Endpoint.Supervisor.apply_or_ignore` -- sees the
    /// freshly-loaded module's exports before the slot ends. Without
    /// this hook, `function_exported?` returned `false` on the
    /// just-loaded module and the Phoenix socket child_spec was
    /// silently dropped from the supervision tree, leaving the WS
    /// channel-join with a nil socket-supervisor lookup.
    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]);

    /// Register the COMPLETE function set (exported + local) of a loaded
    /// module so `trace_pattern/3` can enumerate it.
    ///
    /// `erlang:trace_pattern({M,'_','_'}, ...)` returns the count of functions
    /// the breakpoint matched. With `[local]` (or a `[call_count]` breakpoint)
    /// the match covers ALL functions in the module; the default `global`
    /// scope covers only the exported subset (which `register_module_exports`
    /// already tracks). The full set is needed for the local/`call_count`
    /// enumeration and for `{M,F,'_'}` arity-wildcard counts over locals.
    ///
    /// Default no-op so the empty / mock registries need not track it.
    fn register_module_functions(&self, _module: &Atom, _functions: &[(Atom, u32)]) {}

    /// Drop a module's exports (and full function set) when `code:delete/1`
    /// removes its current code generation, so `function_exported?/3` returns
    /// `false` for it -- matching OTP, which flips the answer on delete, before
    /// any purge.
    ///
    /// The mirror of [`register_module_exports`](Self::register_module_exports):
    /// called in-slot from the `code:delete` dispatch path
    /// (`desplice_and_track_deleted`) so a same-slot `function_exported?` query
    /// after the delete sees the removal before the slot ends, just as the
    /// register hook makes a freshly-loaded module's exports visible mid-slot.
    /// The slot-end path (`Scheduler::unregister_module`) is the canonical site.
    ///
    /// Default no-op so the empty / mock registries need not track it.
    fn unregister_module(&self, _module: &Atom) {}

    /// Count the functions a `trace_pattern` MFA-spec matches in `module`,
    /// the value `erlang:trace_pattern/3` returns.
    ///
    /// - `function = None` matches every function (`{M,'_','_'}`).
    /// - `function = Some(f), arity = None` matches every arity of `f`
    ///   (`{M,f,'_'}`).
    /// - `function = Some(f), arity = Some(a)` matches the single `{M,f,a}`
    ///   (0 or 1).
    /// - `include_locals = false` (the default `global` scope) counts only
    ///   exported functions; `true` (the `[local]` scope, also what
    ///   `[call_count]`/`[call_time]`/`[call_memory]` breakpoints use) counts
    ///   all functions.
    ///
    /// Returns `0` for a module that is not loaded, matching OTP.
    /// Default `0` so the empty / mock registries report no matches.
    fn count_matching_functions(
        &self,
        _module: &Atom,
        _function: Option<&Atom>,
        _arity: Option<u32>,
        _include_locals: bool,
    ) -> usize {
        0
    }
}

/// Hooks the `#[bif]`-generated wrapper invokes on the per-process
/// state to record exceptions and account for reductions.
pub trait BifProcess {
    /// The concrete per-call process context an implementor threads into
    /// `apply_fun`. The interpreter sets this to `ProcessBifCtx<'a>` (a
    /// layer-7 type carrying a borrowed lifetime); layer 5 names it only
    /// through this associated type, so it never has to spell the concrete
    /// type or erase it through a raw pointer.
    ///
    /// The lifetime parameter lets the context borrow from the calling
    /// scheduler slot. HO BIF crates forward `Option<&mut Self::Ctx<'_>>`
    /// down to `apply_fun` without naming or inspecting it.
    type Ctx<'a>;

    /// Record the exception raised by the BIF body. The dispatch
    /// loop checks `is_non_value(result)` after each BIF call and
    /// consumes this exception.
    fn set_exception(&mut self, exc: Exception);

    /// Decrement the reduction counter by the post-scaling cost
    /// computed by the wrapper.
    fn charge_reductions(&mut self, cost: u32);

    /// Invoke a fun term with the given args, returning its result or
    /// the exception it raised.
    ///
    /// Lets higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS match-spec
    /// body funs) dispatch user-supplied fun values without depending on
    /// the interpreter crate (layer 6 -> layer 7 via this trait).
    ///
    /// `fun_term` must be a fun value -- a `Term` whose `Repr` is one of
    /// the fun-shaped variants (export-fun, lambda, etc.). Calling with a
    /// non-fun value raises `error:badarg` per BEAM `erlang:apply/2`
    /// semantics (OTP source: `erts/emulator/beam/bif.c` `apply_2`).
    ///
    /// `ctx` is the per-call process context threaded down from the calling
    /// HO BIF. When `Some`, the fun body executes via a recursive dispatch
    /// loop entry that carries the same `ProcessBifCtx` -- so funs called
    /// from inside `lists:foreach/2`, `ets:foldl/3`, etc., can reach
    /// `spawn/send/monitor/ets:*/lists:*/maps:*` and other process-aware
    /// BIFs. When `None`, the fun body runs without process-BIF access
    /// (matching the v0.4 pre-fix-pass behaviour); this path is reserved
    /// for unit tests and the rare HO BIF invoked outside a scheduler slot.
    fn apply_fun(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception>;

    /// Return true when the last [`Self::apply_fun`] call used this context to
    /// request that the owning process stop at the callback site.
    ///
    /// The default is false for unit-test stubs and non-interpreter hosts.
    /// The interpreter uses this for `erlang:halt` invoked from native
    /// higher-order BIFs: the callback result is only an internal placeholder,
    /// so the native loop must stop before scrutinising it or invoking another
    /// callback.
    fn apply_fun_requested_halt(&self, _ctx: Option<&Self::Ctx<'_>>) -> bool {
        false
    }

    /// Set up a closure for asynchronous trap+resume dispatch (#54 chunks 4-5).
    ///
    /// Called by higher-order BIF bodies that want to park the current process
    /// and resume after the closure returns (instead of running the closure
    /// synchronously via [`Self::apply_fun`]).
    ///
    /// When `Some(())` is returned, the implementation has:
    /// - Placed `args` in the process X-registers.
    /// - Placed the closure's captured environment in the X-registers following
    ///   the args (matching OTP's `call_fun` env layout).
    /// - Pushed an `APPLY_FUN_RETURN_SENTINEL` frame on the call stack.
    /// - Set `self.ip` to the closure's entry label offset.
    ///
    /// The BIF body then returns `BifReturn::ApplyFunCall { cont }` to the
    /// dispatcher; the dispatcher issues `InterpError::ApplyFunRequested`,
    /// and the scheduler parks the process with `pending_apply_fun = Some(cont)`.
    /// The closure runs through the normal preemptible dispatch loop on the
    /// next scheduler slot. On `APPLY_FUN_RETURN_SENTINEL` pop (clean return),
    /// the scheduler calls the HO BIF's resume hook with the closure result.
    ///
    /// Returns `Ok(None)` on stub implementations (unit test stubs) -- the
    /// BIF body falls back to the synchronous [`Self::apply_fun`] path.
    ///
    /// Returns `Err(Exception)` if the fun_term is invalid (badarity, badfun)
    /// or if the closure is an external-fun pointing to a native BIF that cannot
    /// be run asynchronously (the BIF body falls back to [`Self::apply_fun`]
    /// for that variant). Returning `Ok(None)` is always safe as a fallback.
    ///
    /// Only regular closures (fun_label != `u32::MAX`) are set up on the first
    /// call. External-fun references (fun M:F/A) whose target is a native BIF
    /// dispatch synchronously via the BIF table; external-fun references to
    /// user-module functions are deferred to a later chunk.
    fn setup_closure_entry(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Option<()>, Exception> {
        // Default: not a real interpreter; fall back to apply_fun.
        Ok(None)
    }
}

/// Per-pool monomorphization knobs the `#[bif]`-generated wrapper
/// const-folds against. Mirrors the same-named trait in
/// `dreamvm-interp`; v0.2 uses both via blanket impl so existing
/// code compiles unchanged.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Cost multiplier numerator (pool-scaled per BIF cost).
    const COST_MULTIPLIER_NUMERATOR: u32;
    /// Cost multiplier denominator. Conventionally > 0; the macro wrapper
    /// divides with `checked_div(..).unwrap_or(0)`, so a zero denominator
    /// yields cost 0 rather than panicking -- safe but meaningless.
    ///
    /// To express a "free BIF" pool (no reduction charges), set
    /// `COST_MULTIPLIER_NUMERATOR = 0` -- the saturating_mul produces zero
    /// regardless of the denominator, so no division is needed. The previous
    /// sentinel design (DENOMINATOR = 0 → checked_div → None → 0) worked but
    /// conflated "free pool" with the divide guard; NUMERATOR = 0 is the
    /// correct and unambiguous encoding.
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // MockProcess: minimal BifProcess impl for trait-contract testing.
    //
    // Records the fun_term and args from the last apply_fun call so the
    // test can assert the method was reached with the correct values.
    // -----------------------------------------------------------------------

    struct MockProcess {
        apply_fun_called: bool,
        last_fun_term: Option<Term>,
        last_args: Vec<Term>,
        exception: Option<Exception>,
    }

    impl MockProcess {
        fn new() -> Self {
            Self {
                apply_fun_called: false,
                last_fun_term: None,
                last_args: Vec::new(),
                exception: None,
            }
        }
    }

    impl BifProcess for MockProcess {
        type Ctx<'a> = ();

        fn set_exception(&mut self, exc: Exception) {
            self.exception = Some(exc);
        }

        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            self.apply_fun_called = true;
            self.last_fun_term = Some(fun_term.clone());
            self.last_args = args.to_vec();
            // Mock returns the first arg as the result, or Nil if empty.
            Ok(args.first().cloned().unwrap_or(Term::nil()))
        }
    }

    /// Trait-contract test: verify apply_fun is dispatched through the trait
    /// surface and the mock receives the exact fun_term and args passed in.
    ///
    /// Does not test the interpreter implementation; that lives in
    /// dreamvm-interp. This test confirms the trait surface is callable and
    /// the method receives the arguments intact.
    #[test]
    fn apply_fun_trait_surface_dispatches_to_impl() {
        let mut mock = MockProcess::new();
        let fun_term = Term::int(1);
        let arg = Term::int(2);
        let result = mock.apply_fun(&fun_term, std::slice::from_ref(&arg), None);
        assert!(
            mock.apply_fun_called,
            "apply_fun must be called through the BifProcess trait"
        );
        assert_eq!(
            mock.last_fun_term.as_ref(),
            Some(&fun_term),
            "fun_term must be passed through unchanged"
        );
        assert_eq!(
            mock.last_args,
            vec![arg.clone()],
            "args must be passed through unchanged"
        );
        assert_eq!(
            result.unwrap(),
            arg,
            "mock returns first arg; result must match"
        );
    }
}
