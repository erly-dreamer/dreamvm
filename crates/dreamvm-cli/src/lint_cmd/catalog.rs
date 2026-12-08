//! The DVM-L0xx lint catalog: stable IDs, tiers, defaults, and `--explain`
//! pages (E6, `docs/reference/native-lints.md`).
//!
//! The catalog is the source of truth for BOTH tiers. The Tier-A scanner
//! (`scan.rs`) implements a rule for every entry whose `tier` is `A`; the
//! `B` entries are cataloged here -- stable ID, tier annotation, explain page --
//! but carry NO Tier-A rule, because detecting them without type information
//! would ship the false positives that kill lint adoption (the "near-zero false positives for warn-by-default" discipline). Their explain
//! pages say so. The IDs are stable from day one: they appear in user
//! conversations and MUST NOT renumber.

/// Which enforcement vehicle owns a lint's detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Detected by the syn-based scanner in this crate.
    A,
    /// Cataloged here, but detection needs type information / call-graph
    /// reasoning, so the ID and explanation page are reserved and no Tier-A
    /// rule fires for it.
    B,
}

/// A lint's default level -- what it does when nobody passes a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultLevel {
    /// Emitted by default (the warn-by-default majority).
    Warn,
    /// Silent unless `--advisory` opts it in. The heuristic lints whose value
    /// is the explain page + opt-in CI strictness, not a default warning.
    Advisory,
}

/// One catalog entry.
pub struct LintDef {
    /// The stable public ID, e.g. `"DVM-L001"`. Never renumbered.
    pub id: &'static str,
    /// The short kebab slug, e.g. `"blocking-call-in-fiber"`.
    pub slug: &'static str,
    /// Which vehicle detects it.
    pub tier: Tier,
    /// Default level.
    pub default: DefaultLevel,
    /// One-line summary (the finding headline).
    pub title: &'static str,
    /// The blessed pattern -- what to do instead.
    pub blessed: &'static str,
    /// The design section(s) that justify the lint.
    pub doc: &'static str,
    /// The prose body of the `--explain` page.
    pub explain: &'static str,
}

impl LintDef {
    /// The lowercase suppression token this lint answers to inside a
    /// `#[allow(dreamvm::lNNN)]` attribute -- e.g. `"l001"` for `DVM-L001`.
    pub fn suppress_token(&self) -> String {
        suppress_token(self.id)
    }
}

/// The lowercase suppression token for a lint id: `"DVM-L001"` -> `"l001"`.
pub fn suppress_token(id: &str) -> String {
    format!("l{}", &id[5..])
}

/// The full catalog. Order is ID order; `--list` prints it verbatim.
pub const CATALOG: &[LintDef] = &[
    // -- Fiber / suspension (01, 03) ---------------------------------------
    LintDef {
        id: "DVM-L001",
        slug: "blocking-call-in-fiber",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "known-blocking call inside a fiber body",
        blessed: "ProcessSpec::thread for blocking work or Fiber::sleep for a timed wait",
        doc: "process-homes.md",
        explain: "\
A carrier thread runs many fibers. A blocking std/tokio call inside a\n\
`ProcessSpec::fiber` closure freezes that carrier -- and every\n\
other fiber it hosts -- for the duration.\n\
\n\
Flagged: std::fs::*, std::net::*, std::thread::sleep, reqwest::blocking, and\n\
`block_on` calls that appear lexically inside a fiber closure.\n\
\n\
Blessed: move blocking work to a `ProcessSpec::thread` process. In async\n\
Tokio code use `tokio::task::spawn_blocking`. A BIF can use\n\
`#[bif(..., schedule = \"dirty_io\")]` or `#[bif(..., schedule = \"dirty_cpu\")]`,\n\
as appropriate. Use `Fiber::sleep` for a timed wait.",
    },
    LintDef {
        id: "DVM-L002",
        slug: "thread-local-in-fiber",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "thread_local! access inside a fiber body",
        blessed: "keep per-process state in locals or in the closure state",
        doc: "process-homes.md",
        explain: "\
A fiber does not own its carrier thread: a mobile fiber can resume on a\n\
different carrier, and even a pinned one shares its carrier with peers. A\n\
`thread_local!` read/written from a fiber body therefore reaches state that\n\
belongs to the CARRIER, not the process -- the value another fiber left behind.\n\
\n\
Flagged: an unqualified reference by name to a `thread_local!` (or\n\
`std::thread_local!`) static declared in the same file, from inside a fiber closure. A local variable with\n\
the same name is not told apart.\n\
\n\
Blessed: keep per-process state in locals or in the closure state.",
    },
    LintDef {
        id: "DVM-L003",
        slug: "checkpoint-free-hot-loop",
        tier: Tier::B,
        default: DefaultLevel::Advisory,
        title: "long fiber loop with no suspension point",
        blessed: "use Fiber::sleep, Fiber::recv, or Fiber::call where the process waits",
        doc: "process-homes.md",
        explain: "\
A tight loop in a fiber body that never suspends or yields\n\
starves its carrier's other fibers and defeats preemption.\n\
\n\
This lint is heuristic by nature (any path reaching a suspend clears it), so\n\
it is Tier-B / allow-by-default: it exists for the explain page and opt-in CI\n\
strictness. The Tier-A scanner does NOT emit it -- deciding \"no suspend on any\n\
path\" soundly needs control-flow reasoning the syntactic scan cannot do\n\
without crying wolf.\n\
\n\
Blessed: let the fiber suspend at a natural wait using `Fiber::sleep`,\n\
`Fiber::recv`, or `Fiber::call`. In async Tokio code, split long work into\n\
chunks and use `tokio::task::yield_now().await` between chunks.",
    },
    // -- Lifecycle / panics (05) -------------------------------------------
    LintDef {
        id: "DVM-L010",
        slug: "panic-in-drop",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "panic!/unwrap/expect inside a Drop impl",
        blessed: "log-and-swallow in Drop; a destructor must not panic",
        doc: "lifecycle.md",
        explain: "\
On the fiber kill path, a process's destructors run while the runtime is\n\
already unwinding an exit. A panic in a `Drop` impl there is a double panic --\n\
which aborts the whole VM, taking every unrelated process on the node with it.\n\
\n\
Flagged inside an `impl Drop` / `impl std::ops::Drop` (a trait of another path, or a\n\
`Drop` trait declared in the same file, is not the destructor): `panic!`, `unreachable!`, `todo!`,\n\
`unimplemented!`, the `assert*!` family, and `.unwrap()`/`.expect()`\n\
(`_err` variants included).\n\
\n\
Blessed: a destructor logs and swallows. If a cleanup step can fail, log the\n\
error; do not unwrap it.",
    },
    LintDef {
        id: "DVM-L011",
        slug: "process-exit-in-native",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "std::process::exit/abort in a native crate",
        blessed: "return Result<(), ProcessExit> from the process closure",
        doc: "lifecycle.md",
        explain: "\
`std::process::exit` / `abort` (and `libc::exit`/`_exit`) end the OS process --\n\
which is the whole DREAM node. That is not let-it-crash; it is node murder: a\n\
single native process reaches out and kills every other process, scheduler,\n\
and distribution link on the machine.\n\
\n\
Flagged: a call to std::process::exit / abort (also `process::exit` through\n\
`use std::process`) or `libc::exit` / `_exit`, but not the same name under another\n\
path such as `crate::process::exit`, lexically inside\n\
a `ProcessSpec::fiber` / `ProcessSpec::thread` closure or a `#[bif]` fn. The\n\
same call in ordinary host code is not flagged, and Tier A does not follow calls\n\
into other functions, so an exit reached through a helper needs review.\n\
\n\
Blessed: return `Ok(())` for a normal exit or `Err(ProcessExit::stop(reason))`\n\
from the process closure. The supervisor decides whether to restart it.",
    },
    LintDef {
        id: "DVM-L012",
        slug: "spawn-outside-the-model",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "bare thread::spawn / runtime creation in process code",
        blessed: "ProcessSpec::thread for supervised blocking work",
        doc: "lifecycle.md",
        explain: "\
A bare `std::thread::spawn` or a hand-rolled tokio `Runtime`/`Builder` inside\n\
process code creates a unit of work the VM cannot see: no pid, no supervisor,\n\
no link/monitor, no shutdown ordering. It runs (and leaks, and fails) outside\n\
the process model.\n\
\n\
Flagged: thread::spawn, tokio Runtime::new, and Builder::new_multi_thread /\n\
new_current_thread.\n\
\n\
Blessed: `ProcessSpec::thread` gives the work a pid under a supervisor.\n\
For a one-off blocking library call from async Tokio code, use\n\
`tokio::task::spawn_blocking` and await the result.",
    },
    // -- Context misuse (03, 06) -------------------------------------------
    LintDef {
        id: "DVM-L020",
        slug: "blocking-twin-in-wrong-tier",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "blocking facade method in an async or in-scheduler body",
        blessed: "use the async counterpart from an async process or a reentrant BIF",
        doc: "process-homes.md, imports.md, embedding.md",
        explain: "\
The `*_blocking` twins park the calling THREAD until the reply lands. That is\n\
correct on the thread tier. A multi-thread Tokio runtime can hand its worker\n\
off, but the rest of that task still pauses; a current-thread runtime cannot\n\
make progress and DREAM rejects scheduler callbacks outright. The type system\n\
cannot select the async twin automatically because the same facade handles are\n\
also valid on ordinary OS threads.\n\
\n\
Flagged: `call_blocking`, `compile_and_load_blocking`, `eval_blocking`,\n\
`load_beam_bytes_blocking`, `send_blocking`, `cast_blocking`,\n\
`multi_call_blocking`,\n\
and typed introspection's `_blocking` twins called inside an `async fn` or a `#[bif]` fn.\n\
\n\
Blessed: use the async twin (`call`, `compile_and_load`, `eval`,\n\
`load_beam_bytes`, `send`, `cast`) from an async process or a\n\
`#[bif(..., reentrant)]` callback that can suspend. A plain synchronous BIF\n\
cannot await. `reply` is already\n\
synchronous and safe in async contexts. Use `spawn_blocking` when async\n\
code must compose a synchronous API. The runtime boundary is the backstop; this\n\
lint catches the common shapes before they ship.",
    },
    LintDef {
        id: "DVM-L021",
        slug: "ambient-clock-in-process",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "Instant::now / SystemTime::now in process code",
        blessed: "dreamvm::time::monotonic_ns / dreamvm::time::system_time_ns",
        doc: "process-homes.md",
        explain: "\
`Instant::now` / `SystemTime::now` read the ambient OS clock, which is invisible\n\
to time-warp and un-mockable in simulation. A process that samples the wall\n\
clock directly cannot be driven by a deterministic test clock or corrected by\n\
a time-warp event.\n\
\n\
Flagged inside a fiber body or a `#[bif]` fn: `Instant::now` and\n\
`SystemTime::now`.\n\
\n\
Blessed: `dreamvm::time::monotonic_ns` / `dreamvm::time::system_time_ns`. They honor\n\
time-warp and are mockable, so a test can freeze or advance time under the\n\
process.",
    },
    // -- Terms / codec / stores (02) ---------------------------------------
    LintDef {
        id: "DVM-L030",
        slug: "persistent-term-put-in-loop",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "string naming persistent_term:put passed to a call inside a loop",
        blessed: "compute once, put once; persistent_term is a read-mostly store",
        doc: "terms-and-codec.md",
        explain: "\
`persistent_term:put` copies the WHOLE key table on every write, and a later\n\
delete can trigger a global GC. Doing it in a loop turns a read-mostly store\n\
into an O(n * table) hot path and periodic global pauses.\n\
\n\
Flagged (a string heuristic): a string literal naming `persistent_term:put`\n\
passed as an argument to any call or method call inside a `loop`/`for`/`while`.\n\
The scanner does not check that the call evaluates Erlang.\n\
\n\
Blessed: build the value once and `put` it once. If you are writing per-\n\
iteration, you want an ETS table or process state, not persistent_term.",
    },
    LintDef {
        id: "DVM-L031",
        slug: "big-parent-pinned",
        tier: Tier::B,
        default: DefaultLevel::Advisory,
        title: "small slice of a large binary retained long-lived",
        blessed: "copy small slices out of large parents before retaining them",
        doc: "terms-and-codec.md",
        explain: "\
A Rust byte slice borrows its parent storage. Retaining that borrow requires\n\
keeping the parent alive, even when the slice selects only a few bytes.\n\
Likewise, a shared buffer view can retain its entire backing allocation.\n\
\n\
This needs type and lifetime information about the parent and destination,\n\
so it is Tier-B / advisory. The Tier-A scanner does not emit it.\n\
\n\
Blessed: copy the small slice with `.to_vec()` before retaining it. Use\n\
`dreamvm::codec::Bytes::from` on that Vec for a BEAM binary. The\n\
codec's `Decode` already returns owned storage; it does not expose borrowed\n\
sub-binary views.",
    },
    LintDef {
        id: "DVM-L032",
        slug: "hot-eval-import",
        tier: Tier::A,
        default: DefaultLevel::Advisory,
        title: "eval-backed #[import] call inside a loop",
        blessed: "hoist the call out of the loop, or use #[import(process)] where a process context is available",
        doc: "imports.md",
        explain: "\
An isolated `#[import]` call runs in a fresh BEAM helper process: every call\n\
pays process creation and the evaluator. Inside a loop that cost is paid once\n\
per iteration.\n\
\n\
Flagged (advisory, opt in with --advisory): a call inside a loop to a function\n\
declared plain `#[import]` (not `#[import(process)]`) in the same file, as\n\
`name(..)`, `module::name(..)` or `module::eval::name(..)`, where the path\n\
(`crate::`, `self::`, `super::` or module-relative) names that declaration. The\n\
`module::apply::` and `module::fiber::` routes run as the caller and are not\n\
flagged.\n\
\n\
Advisory until the eval bench pins the crossover threshold. Blessed: hoist the\n\
call out of the loop when the result is loop-invariant, or declare the import\n\
`#[import(process)]` and call it from an exclusive process context (it runs as\n\
the calling process).",
    },
    // -- Resources (02, substrate 1.8) -------------------------------------
    LintDef {
        id: "DVM-L040",
        slug: "resource-lock-across-suspend",
        tier: Tier::B,
        default: DefaultLevel::Warn,
        title: "Resource<T> guard held across a wait or moved into a blocking task",
        blessed: "clone-inner / extract-then-compute; do not hold the guard across a hop",
        doc: "terms-and-codec.md",
        explain: "\
Holding a `Resource<T>` lock guard across a wait or moving it into a blocking\n\
task keeps the resource locked while the process is parked, possibly for an\n\
unbounded duration, inviting deadlock and priority\n\
inversion.\n\
\n\
Detecting a guard's live range across a suspend needs borrow/lifetime\n\
reasoning, so it is Tier-B. The Tier-A scanner does not emit it.\n\
\n\
Blessed: clone the inner value out (or extract-then-compute) so the guard drops\n\
BEFORE the suspend, and the resource is free while the process waits.",
    },
    LintDef {
        id: "DVM-L041",
        slug: "env-from-drop",
        tier: Tier::A,
        default: DefaultLevel::Warn,
        title: "runtime operation reached from a Drop impl",
        blessed: "Drop is memory-only; effects belong to on_owner_down",
        doc: "lifecycle.md",
        explain: "\
`Drop` runs at a memory-management moment the runtime does not choose -- mid\n\
GC, mid unwind, on any thread. VM calls and process clock reads from there\n\
may run after the process context is gone.\n\
\n\
Flagged inside a `Drop` impl: call_blocking, compile_and_load_blocking,\n\
eval_blocking, send_blocking, monotonic_ns, and system_time_ns.\n\
\n\
Blessed: Drop is memory only. Effects that must run when an owner dies belong\n\
in `on_owner_down`, which the runtime calls at a defined point with a live\n\
process context.",
    },
    LintDef {
        id: "DVM-L042",
        slug: "resource-in-exit-reason",
        tier: Tier::B,
        default: DefaultLevel::Warn,
        title: "Resource<T> used as an exit/abnormal reason",
        blessed: "exit with a descriptive term; drop the resource first",
        doc: "lifecycle.md",
        explain: "\
An exit reason fans out to every link and monitor of the dying process. If the\n\
reason term contains a `Resource<T>` (a file, a socket), the resource's `Drop`\n\
-- the actual close/release -- is delayed until the LAST recipient finishes\n\
processing the signal. A scarce OS handle is then held open by a crash\n\
notification, for as long as any linked process is slow to drain.\n\
\n\
Detecting a resource inside a reason term needs type information, so it is\n\
Tier-B. The Tier-A scanner does not emit it.\n\
\n\
Blessed: exit with a descriptive term (an atom / a small record). Close or drop\n\
the resource before you exit, so the handle is released promptly regardless of\n\
who is listening.",
    },
    LintDef {
        id: "DVM-L043",
        slug: "await-call-holding-from",
        tier: Tier::B,
        default: DefaultLevel::Warn,
        title: "awaiting an outbound call while holding an un-replied ReplyTo",
        blessed: "defer the reply and keep handling messages",
        doc: "messaging.md",
        explain: "\
Awaiting a blocking outbound `call` inside a callback/receive arm that still\n\
holds an un-replied `ReplyTo` is the reentrancy deadlock: the callee may call\n\
back into this process, which cannot make progress because it is parked on the\n\
outbound call, which is waiting on the callee.\n\
\n\
Deciding \"un-replied\" soundly needs reply-state flow analysis (was the\n\
`ReplyTo` answered before the await on any path?). Shipping the syntactic\n\
approximation would false-positive on the correct reply-then-await shape, so\n\
this is scoped to Tier-B. The Tier-A scanner does not emit it.\n\
\n\
Blessed: keep serving your mailbox while the request is in flight. Either\n\
have another process make the outbound `call` and send back its result, or\n\
`send` a request carrying an explicit reply address and correlation tag.\n\
Keep the original `ReplyTo` and answer it when the tagged result arrives.",
    },
    // -- Codec (02, container coverage B2) ---------------------------------
    LintDef {
        id: "DVM-L050",
        slug: "vec-u8-encoded-as-list",
        tier: Tier::B,
        default: DefaultLevel::Warn,
        title: "Vec<u8> fed to Encode where a binary was meant",
        blessed: "Bytes for an owned byte buffer, &[u8] for a borrowed one",
        doc: "terms-and-codec.md",
        explain: "\
`Vec<T>` -- including `Vec<u8>` -- encodes as a proper Erlang list, one cons\n\
cell per element. So a `Vec<u8>` fed to `Encode` becomes a list of integers,\n\
NOT a binary: a valid-but-bloated term (a cons cell per byte) that fails\n\
quietly-badly -- a wrong-shaped term, not a compile or runtime error. That\n\
silent-wrong profile is exactly what a lint exists to catch.\n\
\n\
Reliably telling \"this Vec<u8> was meant as a binary\" from \"this Vec<u8> is a\n\
genuine list of small integers\" needs type flow into the `Encode` call, so\n\
DVM-L050 is Tier-B. The ID is reserved and cataloged from day one (the\n\
`Vec<u8>`/`Bytes` `Encode` impls also carry doc warnings); the Tier-A scanner\n\
does not emit it.\n\
\n\
Blessed: `Bytes` for an owned byte buffer, `&[u8]` for a borrowed one. Both\n\
encode as an Erlang binary `<<..>>`.",
    },
];

/// Look a lint up by ID or slug. Accepts, case-insensitively: the full ID
/// (`DVM-L001`), the short forms (`L001`, `l1`, `1`), or the slug
/// (`blocking-call-in-fiber`).
pub fn find(query: &str) -> Option<&'static LintDef> {
    let q = query.trim().to_ascii_lowercase();
    // Normalize a numeric-ish query to the canonical id for comparison.
    let numeric = q
        .trim_start_matches("dvm-")
        .trim_start_matches('l')
        .trim_start_matches('-')
        .trim_start_matches('l');
    let as_num: Option<u32> = numeric.parse().ok();
    CATALOG.iter().find(|d| {
        d.id.to_ascii_lowercase() == q
            || d.slug == q
            || as_num.is_some_and(|n| {
                // "DVM-L001" -> 1
                d.id[5..].parse::<u32>().ok() == Some(n)
            })
    })
}

/// Render the `--explain <id>` page for a lint.
pub fn render_explain(def: &LintDef) -> String {
    let tier = match def.tier {
        Tier::A => "A (built into `dreamvm build` / `dreamvm check --lint`)",
        Tier::B => "B (reserved -- needs type information; not emitted by the Tier-A scanner)",
    };
    let default = match def.default {
        DefaultLevel::Warn => "warn (on by default)",
        DefaultLevel::Advisory => "advisory (allow by default; opt in with --advisory)",
    };
    format!(
        "{id}  {slug}\n\
         {underline}\n\
         tier:    {tier}\n\
         default: {default}\n\
         design:  docs/reference/rust-sdk/{doc}\n\
         \n\
         {title}\n\
         \n\
         {explain}\n\
         \n\
         Blessed pattern:\n\
         \x20   {blessed}\n\
         \n\
         Suppress with a comment `// dreamvm-allow({tok})` on the flagged line.\n",
        id = def.id,
        slug = def.slug,
        underline = "-".repeat(def.id.len() + 2 + def.slug.len()),
        tier = tier,
        default = default,
        doc = def.doc,
        title = def.title,
        explain = def.explain,
        blessed = def.blessed,
        tok = def.suppress_token(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for d in CATALOG {
            assert!(seen.insert(d.id), "duplicate id {}", d.id);
            assert!(d.id.starts_with("DVM-L"), "{} bad prefix", d.id);
            assert!(d.id[5..].parse::<u32>().is_ok(), "{} bad number", d.id);
            assert!(!d.explain.is_empty(), "{} empty explain", d.id);
            assert!(!d.blessed.is_empty(), "{} empty blessed", d.id);
        }
    }

    #[test]
    fn suppress_token_derives_from_id() {
        let l010 = find("DVM-L010").unwrap();
        assert_eq!(l010.suppress_token(), "l010");
    }

    #[test]
    fn lookup_accepts_id_shortforms_and_slug() {
        let want = "DVM-L001";
        for q in [
            "DVM-L001",
            "dvm-l001",
            "L001",
            "l1",
            "1",
            "blocking-call-in-fiber",
        ] {
            assert_eq!(find(q).map(|d| d.id), Some(want), "query {q:?}");
        }
        assert!(find("DVM-L999").is_none());
        assert!(find("nonsense").is_none());
    }

    #[test]
    fn every_cataloged_id_is_named_in_the_public_reference() {
        let reference = include_str!("../../../../docs/reference/native-lints.md");
        for def in CATALOG {
            assert!(
                reference.contains(&format!("`{}`", def.id)),
                "docs/reference/native-lints.md omits {}",
                def.id
            );
        }
    }

    #[test]
    fn l050_is_reserved_and_cataloged() {
        // The B2 footgun: reserved, present, Tier-B (no weak Tier-A rule).
        let l050 = find("DVM-L050").expect("L050 is in the initial catalog");
        assert_eq!(l050.tier, Tier::B);
        assert!(l050.explain.contains("Vec<u8>"));
        assert!(l050.blessed.contains("Bytes"));
    }

    #[test]
    fn explain_page_names_tier_default_and_suppression() {
        let page = render_explain(find("DVM-L010").unwrap());
        assert!(page.contains("DVM-L010"));
        assert!(page.contains("tier:"));
        assert!(page.contains("default: warn"));
        assert!(page.contains("// dreamvm-allow(l010)"));
        assert!(page.contains("lifecycle.md"));
    }

    #[test]
    fn explanations_state_the_real_replacements_and_heuristics() {
        let l020 = render_explain(find("DVM-L020").unwrap());
        assert!(l020.contains("`reply` is already"), "reply sync advice");
        let l030 = render_explain(find("DVM-L030").unwrap());
        assert!(l030.contains("string heuristic"));
        let l032 = render_explain(find("DVM-L032").unwrap());
        assert!(!l032.contains("import(inline)"), "the macro rejects inline");
        assert!(l032.contains("#[import(process)]"));
    }
}
