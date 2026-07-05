//! Real-daemon per-ref alias-reply timeline capture (HOP 11 instrument).
//!
//! # Why this exists
//!
//! Ten prior "hops" (`docs/perf/experiments/serving-multisched-stall.md`) proved
//! every INDIVIDUAL mechanism on the serving delivery/wakeup seam robust in
//! isolation -- deterministic strand tests, two `loom` scenarios, a real-thread
//! fault-injection rig over 320k migrations, and a live-interp `.beam` fixture.
//! None reproduced the ~1/36k orphaned `gen_server:call` reply that survives in
//! the FULL +S4 Phoenix serving daemon. That residual is a composition-under-
//! real-load race the models never constructed.
//!
//! This module is a different instrument: it records a lightweight per-ref
//! timeline of the REAL daemon's alias-reply lifecycle -- stage (sender side),
//! convert (receiver-side signal->message fold), and consume (the selective
//! `receive` that finally matches it out) -- and, when a reply is consumed
//! anomalously LATE (the orphan signature: delivered, scannable, but the parked
//! receive skips it and it surfaces ~27ms later in `handle_info`), DUMPS the
//! full captured timeline for that ref. That dump is the full-state snapshot at
//! the actual failure that no model could produce: the real ordered
//! (event, slot, save_ptr, status, home, wake-target) sequence from ingest to
//! the late consume.
//!
//! # Zero-cost when off
//!
//! Gated on the `DREAM_ALIAS_TRACE` env var, read ONCE into a relaxed atomic at
//! [`init_from_env`] (called from daemon boot). Every production call site is
//! `if alias_trace::enabled() { ... }` -- a single relaxed load and a
//! predictable-not-taken branch when disabled; the timeline key/event are never
//! even constructed. Nothing here is reachable unless the operator sets the env
//! var, so a shipped binary that never sets it pays only the branch. This is the
//! same discipline as [`crate::fault_inject`].
//!
//! # Sink
//!
//! `DREAM_ALIAS_TRACE=<path>` writes timeline dumps to `<path>` (append). The
//! sink is a plain file opened in Rust -- independent of the tracing subscriber /
//! `DREAM_LOG_FILE` capture divergence documented in HOP 3 -- so the snapshot is
//! reliably captured on the serve-loop/endpoint boot path where the daemon's own
//! stdout is reopened. Set it to any value without a `/` (e.g. `1`) to dump to
//! stderr instead.

// The instrument is compiled ONLY under the `alias-trace` feature (HOP 15). With
// it off (the shipped default) the `off` stub module below supplies inline no-op
// entry points, so every call site is dead-code-eliminated and the binary
// carries no instrument symbols.
#[cfg(not(feature = "alias-trace"))]
pub use off::*;
#[cfg(feature = "alias-trace")]
pub use on::*;

#[cfg(feature = "alias-trace")]
mod on {
    use std::fmt::Write as _;
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    use erly_symbols::Ref as ErlRef;

    /// Master gate. `false` until [`init_from_env`] sees `DREAM_ALIAS_TRACE`.
    static ENABLED: AtomicBool = AtomicBool::new(false);

    /// Consume-latency (microseconds) at or above which a consume is treated as an
    /// ORPHAN and its timeline dumped. Normal `gen:call` replies consume within a
    /// reduction (sub-millisecond); the documented orphan surfaces ~27ms late. The
    /// default (3000us = 3ms) sits comfortably between. `DREAM_ALIAS_TRACE_THRESHOLD_US`
    /// overrides it.
    static THRESHOLD_US: AtomicU64 = AtomicU64::new(3_000);

    /// Whether an anomalous consume has been captured (cheap post-run "did we catch
    /// one" signal, readable without parsing the sink).
    static ORPHANS_CAPTURED: AtomicU64 = AtomicU64::new(0);

    /// Whether the gate is on. One relaxed load; call BEFORE building any key/event.
    ///
    /// Feature-gated (HOP 15): with `alias-trace` OFF (the shipped default) this is a
    /// compile-time `false`, so `#[inline(always)]` folds every `if enabled()` call
    /// site to `if false` and LLVM eliminates the whole block at -O -- the record
    /// hooks are then unreferenced and stripped at link (nm-verified hook-free on the
    /// message hot path). With the feature ON it is the real one-relaxed-load gate.
    #[inline(always)]
    pub fn enabled() -> bool {
        ENABLED.load(Ordering::Relaxed)
    }

    /// How many anomalously-late consumes were captured this run.
    pub fn orphans_captured() -> u64 {
        ORPHANS_CAPTURED.load(Ordering::Relaxed)
    }

    /// Initialize the gate from `DREAM_ALIAS_TRACE` (+ optional threshold override).
    /// Call once at daemon boot. Idempotent.
    pub fn init_from_env() {
        if let Ok(val) = std::env::var("DREAM_ALIAS_TRACE") {
            if val.is_empty() {
                return;
            }
            if let Ok(us) = std::env::var("DREAM_ALIAS_TRACE_THRESHOLD_US")
                && let Ok(n) = us.parse::<u64>()
            {
                THRESHOLD_US.store(n, Ordering::Relaxed);
            }
            // Establish the state (epoch + sink) before flipping the gate so the
            // first recorded event sees a ready store.
            let _ = state();
            {
                let mut guard = SINK.lock().expect("alias_trace sink poisoned");
                *guard = Some(Sink::open(&val));
            }
            ENABLED.store(true, Ordering::Relaxed);
            emit_line(&format!(
                "# alias_trace ENABLED sink={val:?} threshold_us={}",
                THRESHOLD_US.load(Ordering::Relaxed)
            ));
        }
    }

    /// One recorded lifecycle event for an alias ref.
    #[derive(Clone)]
    struct Event {
        at_us: u64,
        kind: &'static str,
        sched: u32,
        status: &'static str,
        save_ptr: i64,
        slot: i64,
        mailbox_len: i64,
        home: i64,
        detail: &'static str,
    }

    impl Event {
        fn render(&self, out: &mut String) {
            let _ = write!(
                out,
                "  [{:>10}us] {:<8} sched={} status={:<8} save_ptr={:<3} slot={:<3} mbox_len={:<3} home={:<3} {}",
                self.at_us,
                self.kind,
                self.sched,
                self.status,
                fmt_opt(self.save_ptr),
                fmt_opt(self.slot),
                fmt_opt(self.mailbox_len),
                fmt_opt(self.home),
                self.detail,
            );
        }
    }

    fn fmt_opt(v: i64) -> String {
        if v < 0 {
            "-".to_string()
        } else {
            v.to_string()
        }
    }

    /// Timeline map keyed by ref. The map is only touched while [`enabled`]; an
    /// in-flight ref accumulates events until consume, which prunes it (bounding
    /// memory to concurrently-in-flight replies).
    struct State {
        epoch: Instant,
        timelines: Mutex<std::collections::HashMap<ErlRef, Vec<Event>>>,
    }

    static STATE: OnceLock<State> = OnceLock::new();

    fn state() -> &'static State {
        STATE.get_or_init(|| State {
            epoch: Instant::now(),
            timelines: Mutex::new(std::collections::HashMap::new()),
        })
    }

    fn now_us() -> u64 {
        state().epoch.elapsed().as_micros() as u64
    }

    /// The dump sink: a file (append) or stderr.
    enum Sink {
        File(std::fs::File),
        Stderr,
    }

    impl Sink {
        fn open(val: &str) -> Sink {
            if val.contains('/') {
                match OpenOptions::new().create(true).append(true).open(val) {
                    Ok(f) => Sink::File(f),
                    Err(e) => {
                        eprintln!("alias_trace: cannot open sink {val:?}: {e}; using stderr");
                        Sink::Stderr
                    }
                }
            } else {
                Sink::Stderr
            }
        }
    }

    static SINK: Mutex<Option<Sink>> = Mutex::new(None);

    fn emit_line(line: &str) {
        let mut guard = SINK.lock().expect("alias_trace sink poisoned");
        match guard.as_mut() {
            Some(Sink::File(f)) => {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
            Some(Sink::Stderr) | None => {
                eprintln!("{line}");
            }
        }
    }

    fn push_event(alias: &ErlRef, ev: Event) {
        let mut map = state().timelines.lock().expect("alias_trace map poisoned");
        map.entry(alias.clone()).or_default().push(ev);
    }

    /// The sender-side STAGE: an alias-tagged reply is routed to its owner. `home`
    /// is the wake-target scheduler index for the cross-scheduler producer path, or
    /// `-1` for a resident direct push. `detail` distinguishes the routing arm.
    pub fn record_stage(
        alias: &ErlRef,
        sched: u32,
        owner_status: &'static str,
        home: i64,
        detail: &'static str,
    ) {
        push_event(
            alias,
            Event {
                at_us: now_us(),
                kind: "stage",
                sched,
                status: owner_status,
                save_ptr: -1,
                slot: -1,
                mailbox_len: -1,
                home,
                detail,
            },
        );
    }

    /// The receiver-side CONVERT: the owner's drain folds the alias signal into its
    /// mailbox at `slot`, with the scan floor at `save_ptr` and `mailbox_len` entries
    /// after the fold.
    pub fn record_convert(
        alias: &ErlRef,
        sched: u32,
        save_ptr: usize,
        slot: usize,
        mailbox_len: usize,
    ) {
        push_event(
            alias,
            Event {
                at_us: now_us(),
                kind: "convert",
                sched,
                status: "-",
                save_ptr: save_ptr as i64,
                slot: slot as i64,
                mailbox_len: mailbox_len as i64,
                home: -1,
                detail: "signal->msg",
            },
        );
    }

    /// An alias DEACTIVATION (`ProcessTable::remove_alias`): demonitor / unalias /
    /// DOWN auto-removal. Appended to an in-flight ref's timeline ONLY (never
    /// creates a new entry) so a captured orphan shows whether -- and WHEN, relative
    /// to convert -- the alias was deactivated. `was_active` distinguishes a real
    /// deactivation from a no-op remove. Non-terminal.
    pub fn record_deactivate(alias: &ErlRef, was_active: bool) {
        let at = now_us();
        let mut map = state().timelines.lock().expect("alias_trace map poisoned");
        if let Some(v) = map.get_mut(alias) {
            v.push(Event {
                at_us: at,
                kind: "deactiv",
                sched: u32::MAX,
                status: if was_active { "was-active" } else { "no-op" },
                save_ptr: -1,
                slot: -1,
                mailbox_len: -1,
                home: -1,
                detail: "remove_alias",
            });
        }
    }

    /// A monitor DOWN drained for this ref (`Signal::Down`). Appended to an
    /// in-flight ref's timeline ONLY. Shows whether the caller's gen:call took the
    /// DOWN branch (OTP deactivates a `{alias,demonitor}` alias on the DOWN).
    pub fn record_down(alias: &ErlRef) {
        let at = now_us();
        let mut map = state().timelines.lock().expect("alias_trace map poisoned");
        if let Some(v) = map.get_mut(alias) {
            v.push(Event {
                at_us: at,
                kind: "down",
                sched: u32::MAX,
                status: "-",
                save_ptr: -1,
                slot: -1,
                mailbox_len: -1,
                home: -1,
                detail: "monitor DOWN drained",
            });
        }
    }

    /// HOP 12 receive-resume seam: standalone, PRUNING-IMMUNE line for a
    /// gen:call-exit event (demonitor / unalias) or a send-side alias resolve.
    ///
    /// Unlike [`record_deactivate`] / [`record_down`] (which append to an in-flight
    /// ref's timeline ONLY, and so are invisible once a consume prunes the entry),
    /// this writes a standalone `# <tag> <ref> ...` line straight to the sink,
    /// tagged with the canonical [`fmt_ref`] so the orphaned ref can be
    /// cross-referenced across the WHOLE run -- including events that happen AFTER
    /// the timeline entry was consumed/pruned. This is exactly the datum the HOP 11
    /// 5-event instrument could not surface: whether the owner's gen:call demonitored
    /// (or unaliased) THIS ref at all, and if so whether the alias was still in the
    /// table at that moment. Correlate by grepping the ref id in the sink.
    pub fn record_exit_event(tag: &str, alias: &ErlRef, detail: &str) {
        emit_line(&format!(
            "# {:<8} {} at={}us {}",
            tag,
            fmt_ref(alias),
            now_us(),
            detail
        ));
    }

    /// HOP 14 MINT-SITE tag: an `erlang:monitor(_, _, [{alias, demonitor}])` alias
    /// was just minted, naming the gen.erl CALLER function so the orphaned ref's
    /// mint API is confirmed from real-daemon data (not inferred). The `mfa` is the
    /// caller's `{Module, Function, Arity}` string resolved via `function_at_ip` at
    /// the call site -- `gen:do_call/4` (synchronous, then parks awaiting the ref)
    /// vs `gen:do_send_request/3` (asynchronous, returns the ReqId and runs on).
    /// Standalone, pruning-immune line keyed on the ref (like [`record_exit_event`])
    /// so the mint survives the consume-prune and can be grepped for the orphaned
    /// ref across the whole run. This is the datum that names the FIFTH abandon path
    /// (HOP 12/13 left the mint API as the only live lead).
    pub fn record_mint(alias: &ErlRef, by: &str, mfa: &str) {
        emit_line(&format!(
            "# {:<8} {} at={}us by={by} mint_site={mfa}",
            "mint",
            fmt_ref(alias),
            now_us(),
        ));
    }

    /// HOP 15 MIS-REMOVAL detector: `remove_message` consumes the message at the
    /// SAVE POINTER, relying on the invariant that `save_ptr` still addresses the
    /// message `LoopRec` matched into `X[0]`. When the term that WILL be removed does
    /// not match the term `X[0]` holds, `save_ptr` moved between the match and the
    /// remove -- the mint->pre-park mis-removal seam. Standalone, pruning-immune
    /// line; `held` lists the aliases the mis-removing process is holding (the leaked
    /// candidate). Correlate by grepping the pid / ref in the sink.
    #[allow(clippy::too_many_arguments)]
    pub fn record_mis_remove(
        pid: &str,
        save_ptr: usize,
        matched_shape: &str,
        remove_shape: &str,
        mfa: &str,
        held: &[ErlRef],
    ) {
        let held_s: Vec<String> = held.iter().map(fmt_ref).collect();
        emit_line(&format!(
            "# {:<8} by={pid} at={}us save_ptr={save_ptr} matched=[{matched_shape}] removing=[{remove_shape}] mfa={mfa} held={held_s:?}",
            "MIS-REMOVE",
            now_us(),
        ));
    }

    /// The receiver-side DROP: the alias deactivated before the owner drained it
    /// (OTP `handle_altact_msg` inactive-alias drop). Terminal for the ref.
    pub fn record_drop(alias: &ErlRef, sched: u32) {
        push_event(
            alias,
            Event {
                at_us: now_us(),
                kind: "drop",
                sched,
                status: "-",
                save_ptr: -1,
                slot: -1,
                mailbox_len: -1,
                home: -1,
                detail: "alias inactive",
            },
        );
        finish(alias, false, 0);
    }

    /// The CONSUME: a selective `receive` matched the alias-tagged reply out of the
    /// mailbox at `save_ptr`. If the reply sat in the mailbox longer than the orphan
    /// threshold (measured from its FIRST recorded event), the full timeline is
    /// dumped -- that is the orphan snapshot.
    pub fn record_consume(alias: &ErlRef, sched: u32, save_ptr: usize, mailbox_len: usize) {
        let at = now_us();
        push_event(
            alias,
            Event {
                at_us: at,
                kind: "consume",
                sched,
                status: "-",
                save_ptr: save_ptr as i64,
                slot: -1,
                mailbox_len: mailbox_len as i64,
                home: -1,
                detail: "receive matched",
            },
        );
        // Latency from the FIRST event (stage) to this consume.
        let first = {
            let map = state().timelines.lock().expect("alias_trace map poisoned");
            map.get(alias).and_then(|v| v.first()).map(|e| e.at_us)
        };
        let latency = first.map(|f| at.saturating_sub(f)).unwrap_or(0);
        let orphan = latency >= THRESHOLD_US.load(Ordering::Relaxed);
        finish(alias, orphan, latency);
    }

    /// Terminal handling for a ref: dump-if-orphan, then prune to bound memory.
    fn finish(alias: &ErlRef, orphan: bool, latency_us: u64) {
        let events = {
            let mut map = state().timelines.lock().expect("alias_trace map poisoned");
            map.remove(alias)
        };
        let Some(events) = events else { return };
        if !orphan {
            return;
        }
        ORPHANS_CAPTURED.fetch_add(1, Ordering::Relaxed);
        let mut out = String::new();
        let _ = writeln!(
            out,
            "==== ORPHAN alias reply {} : consumed {}us after stage ({} events) ====",
            fmt_ref(alias),
            latency_us,
            events.len()
        );
        for ev in &events {
            ev.render(&mut out);
            out.push('\n');
        }
        // Analysis hints: the composite inconsistency the models never constructed.
        annotate(&events, &mut out);
        out.push_str("==== end orphan ====");
        emit_line(&out);
    }

    /// Point out the composite inconsistency in a captured orphan timeline: the
    /// convert-vs-save_ptr relationship, cross-scheduler moves, and stage routing --
    /// the exact combination the single-mechanism models could not produce.
    fn annotate(events: &[Event], out: &mut String) {
        let convert = events.iter().find(|e| e.kind == "convert");
        let consume = events.iter().find(|e| e.kind == "consume");
        let stages: Vec<&Event> = events.iter().filter(|e| e.kind == "stage").collect();
        let converts = events.iter().filter(|e| e.kind == "convert").count();

        if let Some(c) = convert {
            if c.slot >= 0 && c.save_ptr >= 0 && c.slot < c.save_ptr {
                let _ = writeln!(
                    out,
                    "  ! convert landed at slot {} BEHIND save_ptr {} -- scan floor already past it (the tail-theorem violation the models proved unreachable)",
                    c.slot, c.save_ptr
                );
            } else if c.slot >= 0 && c.save_ptr >= 0 {
                let _ = writeln!(
                    out,
                    "  . convert at slot {} at/after save_ptr {} (tail-consistent) -- yet the reply was still consumed late",
                    c.slot, c.save_ptr
                );
            }
        } else {
            let _ = writeln!(
                out,
                "  ! NO convert event recorded before consume -- the reply reached the mailbox by a path the convert hook did not see"
            );
        }
        if converts > 1 {
            let _ = writeln!(out, "  ! {converts} convert events (double-fold?)");
        }
        // Cross-scheduler movement of the stage/convert/consume trio.
        let scheds: std::collections::BTreeSet<u32> = events.iter().map(|e| e.sched).collect();
        if scheds.len() > 1 {
            let _ = writeln!(
                out,
                "  * spans schedulers {:?} (the migration is in the timeline)",
                scheds
            );
        }
        if let (Some(c), Some(k)) = (convert, consume) {
            let gap = (k.at_us as i64) - (c.at_us as i64);
            let _ = writeln!(out, "  * convert->consume gap {gap}us");
            if gap > 1000 {
                let _ = writeln!(
                    out,
                    "  ! convert->consume gap > 1ms: the reply was a mailbox MESSAGE the receiver did NOT consume at a matching receive -- it was NOT parked in gen:call (a parked receiver consumes in ~1us). This is an alias-LIFETIME miss, not a lost wakeup / save_ptr skip."
                );
            }
        }
        // Did the caller take the gen:call DOWN branch for this ref?
        if events.iter().any(|e| e.kind == "down") {
            let _ = writeln!(
                out,
                "  * a monitor DOWN was drained for this ref -- caller may have taken the gen:call DOWN branch (OTP deactivates the alias there)."
            );
        } else {
            let _ = writeln!(
                out,
                "  * NO monitor DOWN drained for this ref -- the caller did NOT leave gen:call via the DOWN branch."
            );
        }
        // Alias deactivation timing relative to convert -- the HOP 3 candidate (b) test.
        let deactiv = events.iter().find(|e| e.kind == "deactiv");
        match (deactiv, convert) {
            (None, _) => {
                let _ = writeln!(
                    out,
                    "  ! alias was NEVER deactivated in this timeline -- the caller left gen:call (or the alias's demonitor path) without deactivating the alias, so the late reply CONVERTED instead of being dropped."
                );
            }
            (Some(d), Some(c)) => {
                let rel = (d.at_us as i64) - (c.at_us as i64);
                let _ = writeln!(
                    out,
                    "  ! alias deactivated {rel}us relative to convert ({} convert) -- OTP drops a reply whose alias deactivated before conversion; here the ordering let the reply convert.",
                    if rel >= 0 { "AFTER" } else { "BEFORE" }
                );
            }
            (Some(_), None) => {}
        }
        for s in &stages {
            if s.home >= 0 {
                let _ = writeln!(
                    out,
                    "  * stage routed cross-scheduler, wake->home {} ({})",
                    s.home, s.detail
                );
            } else {
                let _ = writeln!(out, "  * stage resident push ({})", s.detail);
            }
        }
    }

    /// Canonical-ish ref rendering: the significant id words, so the sink line can
    /// be cross-referenced with the app-level `#Ref<...>` in the `handle_info`
    /// warning (the last id word matches the trailing number OTP prints).
    fn fmt_ref(r: &ErlRef) -> String {
        let ids = r.ids();
        let mut s = String::from("#Ref<");
        s.push_str(&r.creation().to_string());
        for id in ids {
            s.push('.');
            s.push_str(&id.to_string());
        }
        s.push('>');
        s
    }
}

#[cfg(not(feature = "alias-trace"))]
mod off {
    //! Zero-cost stubs for the shipped build (`alias-trace` off). Every entry
    //! point is an `#[inline(always)]` no-op, so each `if alias_trace::enabled()`
    //! call site folds to `if false { <nop> }` and LLVM strips it whole -- the
    //! message hot path carries no instrument code or symbols (nm-verified).
    use erly_symbols::Ref as ErlRef;

    /// Compile-time-`false` gate (shipped default): folds every call site away.
    #[inline(always)]
    pub fn enabled() -> bool {
        false
    }
    /// No-op boot hook: `DREAM_ALIAS_TRACE` is inert without the feature.
    #[inline(always)]
    pub fn init_from_env() {}
    /// No orphans can be captured with the instrument compiled out.
    #[inline(always)]
    pub fn orphans_captured() -> u64 {
        0
    }
    /// No-op stub for the sender-side stage hook (feature off).
    #[inline(always)]
    pub fn record_stage(_: &ErlRef, _: u32, _: &'static str, _: i64, _: &'static str) {}
    /// No-op stub for the receiver-side convert hook (feature off).
    #[inline(always)]
    pub fn record_convert(_: &ErlRef, _: u32, _: usize, _: usize, _: usize) {}
    /// No-op stub for the alias-deactivation hook (feature off).
    #[inline(always)]
    pub fn record_deactivate(_: &ErlRef, _: bool) {}
    /// No-op stub for the monitor-DOWN hook (feature off).
    #[inline(always)]
    pub fn record_down(_: &ErlRef) {}
    /// No-op stub for the standalone exit-event hook (feature off).
    #[inline(always)]
    pub fn record_exit_event(_: &str, _: &ErlRef, _: &str) {}
    /// No-op stub for the mint-site hook (feature off).
    #[inline(always)]
    pub fn record_mint(_: &ErlRef, _: &str, _: &str) {}
    /// No-op stub for the receiver-side drop hook (feature off).
    #[inline(always)]
    pub fn record_drop(_: &ErlRef, _: u32) {}
    /// No-op stub for the consume hook (feature off).
    #[inline(always)]
    pub fn record_consume(_: &ErlRef, _: u32, _: usize, _: usize) {}
    /// No-op stub for the mis-removal detector hook (feature off).
    #[inline(always)]
    pub fn record_mis_remove(_: &str, _: usize, _: &str, _: &str, _: &str, _: &[ErlRef]) {}
}
