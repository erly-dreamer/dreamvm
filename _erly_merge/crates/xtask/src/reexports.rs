//! `check-reexports` -- the re-export gap gate.
//!
//! # The rule
//!
//! A crate whose *public surface* mentions a type owned by another
//! workspace crate must make that type nameable **from its own root**. A
//! consumer that pattern-matches
//! `SupervisorClientError::UnexpectedReply { term }` has to be able to
//! write `use erly_supervisor_tokio::TermDescription;` -- not
//! `erly_supervisor_tokio::error::TermDescription`, and certainly not
//! `erly_etf::TermDescription` behind a dependency it has no other
//! reason to take, on a crate whose version it now has to keep in step.
//! `AGENTS.md` carries this as a pitfall in three separate entries, and
//! every one of them says *at the crate root*; it kept recurring
//! because nothing checked it.
//!
//! Precisely: an item counts as nameable when the module *the signature
//! spells it through* either lists it directly or carries a `use` whose
//! target it is. For the overwhelming majority of the workspace that
//! module is the root, because the signature renders a bare `Term` or
//! `TermDescription` and the root is the only place a bare name can
//! come from. A `pub use` sitting in `error.rs` therefore does not
//! clear such a gap: `erly_supervisor_tokio::error::Foo` is a path the
//! consumer has to know to go looking for, which is the friction the
//! pitfall entries describe.
//!
//! The one case that is not the root is a crate whose own signatures
//! spell the module. `erly-cluster` is organised into five domain
//! modules and its root returns `Result<system::SystemInfo, _>` and
//! `Vec<code::ModuleEntry>`; `erly_cluster::system::SystemInfo` is the
//! path the reader is already looking at, so nothing is being guessed
//! at and no dependency is being forced. Requiring a second flat name
//! at the root would give that crate two names for one type and
//! contradict its own rendered API.
//!
//! So the rule is one rule -- *the path the signature prints has to
//! resolve* -- and "at the root" is what it reduces to whenever the
//! signature prints a bare name. That keeps the failure message honest,
//! which was the original objection to accepting submodules: the
//! message names the spelling the author's own code produced, and the
//! fix it instructs is the one that makes that spelling work.
//!
//! Public surface, precisely, means the type appears in one of:
//!
//! - a public struct field or enum-variant field,
//! - a public function or inherent-method signature (input or output),
//! - a public type alias, associated type (its default *and* its
//!   bounds), free `const`, associated `const`, or `static`,
//! - a bound or default on a public type definition's own generic
//!   parameters (`pub struct FleetSession<'a, A: erly_erldist::Adapter>`),
//! - a public trait's supertraits (`pub trait Foo: erly_erldist::Adapter`).
//!
//! A crate that *re-exports* a foreign workspace trait owes the same
//! names for that trait's own definition -- its method signatures,
//! associated types and consts, generic parameters and supertraits.
//! `pub use erly_erldist::AsyncAdapter;` hands the consumer an
//! authoring surface, and nobody can write `impl AsyncAdapter for T`
//! without spelling `EnqueueError`. None of those items live in the
//! re-exporting crate's JSON, so seeing them at all needs the whole
//! workspace corpus loaded up front; see [`Corpus`]. The walk stops at
//! **depth 1**: a workspace trait mentioned by a re-exported trait's own
//! definition is recorded as a name the crate owes, but its methods are
//! not walked in turn. Whether such a re-export is a genuine authoring
//! surface or only a bound the crate instantiates is a judgement the
//! gate cannot make -- that is what the ledger's reasons are for.
//!
//! Trait-impl method signatures are deliberately *not* counted: their
//! types come from the trait's own definition, and the consumer reaches
//! them through the trait (`?`, `.into()`) without naming them.
//! Free-function generic bounds are likewise not counted -- the caller
//! passes a concrete argument and never spells the bound. A *type's*
//! parameters are different: `FleetSession<'_, A>` cannot be written
//! down, stored in a struct, or wrapped in a helper without satisfying
//! `A: Adapter`, which is why `erly-cluster-fanout`'s own doctest opens
//! `use erly_cluster_fanout::{Adapter, FleetSession, Pool};`. `where`
//! clauses stay out on both: rustdoc puts associated-type and lifetime
//! predicates there too, and the inline-bound form is what the
//! declarations in this workspace actually use.
//!
//! # Why rustdoc JSON
//!
//! A regex prototype of this check ran at roughly a 5% false-positive
//! rate, and the classes it could not see are exactly the ones a
//! text scanner never can:
//!
//! - an enum *variant* named after a type (`MsaccState::Port`,
//!   `PidInfo::Mfa`) reads as a reference to `Port` / `Mfa`;
//!   a *private* field inside a `pub struct` reads as public surface;
//! - conversely, an inherent method on a re-exported type is public
//!   surface even though the method's own module is private -- the
//!   regex pass wrongly cleared `erly-anchor` on exactly that basis.
//!
//! rustdoc's `--output-format json` has already done name resolution
//! and visibility stripping: its `index` contains the public API and
//! nothing else, `paths` maps every referenced item to its defining
//! crate, and `external_crates` names that crate. Variants, fields and
//! types are distinct node kinds, so the ambiguity the regex could not
//! resolve does not arise. A gate that cries wolf gets disabled; this
//! one resolves rather than guesses.
//!
//! The cost is a nightly toolchain (rustdoc JSON is unstable) and one
//! `cargo doc` over the workspace. Precedent for the first is
//! `check-msrv`, which likewise needs a toolchain the day-to-day build
//! does not use; the second is seconds once warm.
//!
//! # Which features
//!
//! `--all-features`. The rule is about what a consumer can be handed,
//! and a consumer who turns a feature on is handed the feature's types
//! on the same terms as any other. Measuring the default set instead
//! made coverage an accident of cargo's workspace feature unification:
//! `erly-otp-harness`'s `mock` is off by default and `MockAdapter` --
//! which `AGENTS.md` makes the canonical shared mock for every
//! phase-9.5 wrapper -- was not in its JSON at all, while
//! `erly-erldist`'s `test-helpers` *was*, because another member
//! happened to enable it. Neither outcome was a decision.
//!
//! The residue this leaves is genuine: a crate with mutually exclusive
//! features cannot be measured in one pass, and one with a feature that
//! does not build under `--all-features` fails the doc build outright.
//! The workspace has neither today. If one appears, the honest fix is
//! to measure that crate in a second pass, not to narrow the sweep.
//!
//! # The baseline
//!
//! Resolving the workspace as it stands turns up several hundred of
//! these. `crates/xtask/reexport-baseline.txt` is the ledger: every one
//! the gate currently tolerates, one per line, with a reason. Almost
//! all of them are debt, not judgements -- the ledger is what lets the
//! rule be enforced from today forward without a several-hundred-line
//! sweep first. The gate fails on any gap absent from the ledger, and
//! equally on any ledger line that no longer corresponds to a real gap
//! -- so the file can only shrink, and a gap that is fixed cannot
//! silently come back.
//!
//! Reasons are free text and exist to be read in review. `todo:` marks
//! debt; anything else is a deliberate exemption and has to argue for
//! itself. Two reasons the gate acts on itself, both compared with
//! case, whitespace and hyphens ignored so a hand-typed variant is not
//! a way round them:
//!
//! - `todo:unreviewed` is what `--write-baseline` writes for a gap it
//!   has not seen before, and the gate *rejects* it, so
//!   `check-reexports --write-baseline && git commit` cannot launder a
//!   fresh gap into the ledger without someone writing down what it is.
//! - `todo:pre-dates-the-gate` is the one reason that is checkable
//!   without judgement, because it is not a claim about the code: it
//!   says the gap is already carried on the integration branch. The
//!   gate reads that branch's committed ledger and fails on any line
//!   claiming it that the branch does not have. Six lines in the first
//!   generation of this file claimed it for gaps an unmerged same-batch
//!   commit had just introduced; this is the arithmetic that catches
//!   that, and it needs no rustdoc at all.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use cargo_metadata::MetadataCommand;
use serde_json::Value;

/// Where the ledger of accepted gaps lives, relative to the workspace root.
const BASELINE_PATH: &str = "crates/xtask/reexport-baseline.txt";

/// Target directory for the rustdoc-JSON build, relative to the
/// workspace root. Kept apart from `target/` so the nightly artifacts
/// never invalidate the pinned-toolchain build cache.
const DOC_TARGET_DIR: &str = "target/rustdoc-json";

/// Reason `--write-baseline` writes for a gap it has not seen before.
/// The gate rejects it, so a regeneration cannot quietly become an
/// exemption.
const UNREVIEWED: &str = "todo:unreviewed";

/// Reason claiming a gap was already on the integration branch when the
/// gate started measuring. Unlike every other reason it is checkable
/// without judgement -- see [`pre_dates_reference`].
const PRE_DATES: &str = "todo:pre-dates-the-gate";

/// One missing re-export: consumer crate, and the foreign type it
/// mentions but does not make nameable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Gap {
    /// Package name of the crate with the gap (`erly-supervisor-tokio`).
    crate_name: String,
    /// Ledger key: `<defining_crate>::<TypeName>`, exactly what the
    /// missing `pub use` would spell.
    key: String,
    /// Full definition path, for the human-facing message.
    full_path: String,
    /// Where the type is mentioned, e.g. `SupervisorClientError::UnexpectedReply field`.
    site: String,
    /// `file:line` of that mention.
    loc: String,
}

pub fn check(write_baseline: bool) -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = PathBuf::from(metadata.workspace_root.as_str());

    // Underscored crate name -> package name, for every workspace member
    // with a library target. `paths` in the rustdoc JSON names crates in
    // their underscored form; the ledger and error messages use the
    // package name.
    let mut lib_crates: HashMap<String, String> = HashMap::new();
    for id in &metadata.workspace_members {
        let pkg = &metadata[id];
        if pkg.targets.iter().any(|t| t.is_lib()) {
            lib_crates.insert(pkg.name.replace('-', "_"), pkg.name.to_string());
        }
    }

    let toolchain = rustdoc_toolchain()?;
    let doc_dir = build_rustdoc_json(&root, &toolchain)?;
    let corpus = Corpus::load(&doc_dir, &lib_crates)?;

    let mut gaps: Vec<Gap> = Vec::new();
    for underscored in lib_crates.keys() {
        let crate_name = &lib_crates[underscored];
        let doc = &corpus.docs[underscored].doc;
        gaps.extend(
            analyse_crate(crate_name, doc, &lib_crates, &corpus).map_err(|e| {
                format!("check-reexports: analysing {crate_name}: {e} (rustdoc JSON format drift?)")
            })?,
        );
    }
    gaps.sort();
    gaps.dedup_by(|a, b| a.crate_name == b.crate_name && a.key == b.key);

    let baseline_path = root.join(BASELINE_PATH);
    let baseline = load_baseline(&baseline_path)?;
    if write_baseline {
        return write_baseline_file(&gaps, &baseline, &baseline_path);
    }
    report(
        &gaps,
        &baseline,
        &baseline_path,
        pre_dates_reference(&root).as_ref(),
    )
}

/// Rewrite the ledger from the measured gaps.
///
/// Reasons already on file are preserved verbatim; anything newly
/// measured is written as `todo:unreviewed`, which the gate rejects --
/// so a regeneration cannot land as a commit until someone has said
/// what each new line is.
fn write_baseline_file(
    gaps: &[Gap],
    existing: &BTreeMap<(String, String), String>,
    path: &Path,
) -> Result<(), String> {
    let mut out = String::from(
        "# Re-export gaps the gate currently tolerates -- see\n\
         # `cargo xtask check-reexports`.\n\
         #\n\
         # Every line is a public-surface mention of a workspace type that the\n\
         # mentioning crate does not make nameable at the path its own signature\n\
         # spells. Format:\n\
         #\n\
         #   <crate>  <defining_crate>::<Type>  <reason>\n\
         #\n\
         # Most of these are debt, not judgements. The ledger is what let the\n\
         # rule start being enforced without a several-hundred-line sweep first;\n\
         # `todo:` marks a line in that bucket. Any other reason is a deliberate\n\
         # exemption and has to argue for itself.\n\
         #\n\
         # Two reasons the gate acts on itself, matched with case, whitespace and\n\
         # hyphens ignored so a respelling is not a way round them:\n\
         #\n\
         #   todo:unreviewed          what `--write-baseline` writes for a gap it\n\
         #                            has not seen before. The gate rejects it, so\n\
         #                            a regeneration cannot be committed as-is.\n\
         #   todo:pre-dates-the-gate  a claim that the gap is already carried on\n\
         #                            the integration branch. The gate reads that\n\
         #                            branch's own committed ledger and fails on\n\
         #                            any line claiming it that the branch does\n\
         #                            not have.\n\
         #\n\
         # The gate fails on any gap missing from this file AND on any line here\n\
         # that no longer describes a real gap, so the ledger only shrinks. Fix a\n\
         # gap by adding the `pub use` where the signature points -- the crate's\n\
         # `lib.rs` when it renders a bare name, which is almost always; the\n\
         # module it names when it renders `module::Type` -- syncing the scope\n\
         # doc's API block in the same commit, and deleting the line.\n\
         #\n\
         # Regenerating over unmerged work: `--write-baseline` measures the tree\n\
         # you are standing on, so a gap your own branch just introduced is\n\
         # indistinguishable from one that was always there. That is what\n\
         # `todo:pre-dates-the-gate` is checked against the integration branch\n\
         # for: six lines in the first generation of this file claimed it falsely\n\
         # for gaps a same-batch commit had introduced, and the check is pure\n\
         # arithmetic over this file's own history -- no rustdoc, no judgement.\n\
         # `ERLY_REEXPORT_BASELINE_REF` names the branch; `origin/main` then\n\
         # `main` by default. Standing directly on the integration branch makes\n\
         # the check vacuous, and the gate says so in its output when it is.\n\
         #\n\
         # Surface is measured under `--all-features`. Feature-gated public\n\
         # surface is still public surface, and measuring the default set made\n\
         # coverage an accident of cargo's workspace feature unification.\n\n",
    );
    let mut new_entries = 0usize;
    for g in gaps {
        let key = (g.crate_name.clone(), g.key.clone());
        let reason = match existing.get(&key) {
            Some(r) => r.clone(),
            None => {
                new_entries += 1;
                UNREVIEWED.to_string()
            }
        };
        out.push_str(&format!("{}\t{}\t{}\n", g.crate_name, g.key, reason));
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    eprintln!(
        "check-reexports: wrote {} entries to {} ({new_entries} newly measured)",
        gaps.len(),
        path.display()
    );
    if new_entries > 0 {
        eprintln!(
            "check-reexports: {new_entries} new {} marked `{UNREVIEWED}`; the gate rejects \
             that marker, so each needs a verdict before this file can be committed.\n  \
             Measure against the merge base before calling one pre-existing -- \
             `git diff $(git merge-base origin/main HEAD)..HEAD -- crates/<crate>/src/` \
             will show whether your own branch introduced the mention.",
            if new_entries == 1 { "entry" } else { "entries" }
        );
    }
    Ok(())
}

/// Compare the measured gaps against the ledger and render the verdict.
fn report(
    gaps: &[Gap],
    baseline: &BTreeMap<(String, String), String>,
    baseline_path: &Path,
    pre_dates: Option<&PreDatesReference>,
) -> Result<(), String> {
    let measured: BTreeSet<(String, String)> = gaps
        .iter()
        .map(|g| (g.crate_name.clone(), g.key.clone()))
        .collect();

    let unlisted: Vec<&Gap> = gaps
        .iter()
        .filter(|g| !baseline.contains_key(&(g.crate_name.clone(), g.key.clone())))
        .collect();
    let stale: Vec<&(String, String)> =
        baseline.keys().filter(|k| !measured.contains(*k)).collect();

    let mut problems = String::new();
    if !unlisted.is_empty() {
        problems.push_str(
            "check-reexports: public surface mentions a workspace type the crate does not \
             make nameable at the path its own signature spells.\n  Add \
             `pub use <crate>::<Type>;` -- at the crate root when the signature renders a \
             bare name, or in the module the signature names when it renders \
             `module::Type` -- and sync the scope doc's API block. Or, if the \
             mention is genuinely not something a consumer has to name, add a line to\n  ",
        );
        problems.push_str(&baseline_path.display().to_string());
        problems.push_str(" with a reason that is not `todo`.\n\n");
        let mut by_crate: BTreeMap<&str, Vec<&Gap>> = BTreeMap::new();
        for g in &unlisted {
            by_crate.entry(&g.crate_name).or_default().push(g);
        }
        for (crate_name, entries) in by_crate {
            problems.push_str(&format!("  {crate_name}\n"));
            for g in entries {
                problems.push_str(&format!(
                    "    {:<44} {} at {}\n      (defined as {})\n",
                    g.key, g.site, g.loc, g.full_path
                ));
            }
        }
    }
    if !stale.is_empty() {
        if !problems.is_empty() {
            problems.push('\n');
        }
        problems.push_str(&format!(
            "check-reexports: {} baseline {} no longer {} a real gap. \
             The ledger only shrinks -- delete {} from {}:\n",
            stale.len(),
            if stale.len() == 1 { "entry" } else { "entries" },
            if stale.len() == 1 {
                "describes"
            } else {
                "describe"
            },
            if stale.len() == 1 {
                "this line"
            } else {
                "these lines"
            },
            baseline_path.display()
        ));
        for (crate_name, key) in stale {
            problems.push_str(&format!("  {crate_name}\t{key}\n"));
        }
    }

    // `--write-baseline` marks anything it has not seen before as
    // `todo:unreviewed`. Accepting that marker at check time would make
    // `check-reexports --write-baseline && git commit` a working way to
    // launder a fresh gap into the ledger, with diff review as the only
    // backstop. Reject it here so the laundering path is closed in the
    // tool rather than in a habit.
    let unreviewed: Vec<&(String, String)> = baseline
        .iter()
        .filter(|(_, reason)| is_marker(reason, UNREVIEWED))
        .map(|(k, _)| k)
        .collect();
    if !unreviewed.is_empty() {
        if !problems.is_empty() {
            problems.push('\n');
        }
        problems.push_str(&format!(
            "check-reexports: {} baseline {} still marked `{UNREVIEWED}` in {}.\n  \
             That marker is what `--write-baseline` writes for a gap nobody has looked \
             at yet. Fix the gap with a root `pub use`, or replace the marker with a \
             reason that says what the gap is and why it stays:\n",
            unreviewed.len(),
            if unreviewed.len() == 1 {
                "entry is"
            } else {
                "entries are"
            },
            baseline_path.display()
        ));
        for (crate_name, key) in unreviewed {
            problems.push_str(&format!("  {crate_name}\t{key}\n"));
        }
    }

    // `todo:pre-dates-the-gate` is the one reason the gate can check
    // mechanically, because it is not a claim about the code at all: it
    // says the gap is already carried on the integration branch. Either
    // that branch's ledger has the line or it does not. No rustdoc, no
    // judgement -- and the first generation of this file got six of them
    // wrong, all of which this arithmetic would have caught.
    let unverifiable: Vec<&(String, String)> = match pre_dates {
        Some(reference) => baseline
            .iter()
            .filter(|(_, reason)| is_marker(reason, PRE_DATES))
            .map(|(k, _)| k)
            .filter(|k| !reference.keys.contains(*k))
            .collect(),
        None => Vec::new(),
    };
    if !unverifiable.is_empty() {
        let reference = pre_dates.expect("non-empty only when a reference was resolved");
        if !problems.is_empty() {
            problems.push('\n');
        }
        problems.push_str(&format!(
            "check-reexports: {} baseline {} `{PRE_DATES}` for a gap `{}` does not carry.\n  \
             That reason is a claim about the integration branch, not about your \
             worktree: it says the gap was already there. These were measured off a \
             tree that has your own unmerged work in it, so a mention your branch \
             introduced is indistinguishable from one that was always there -- which \
             is exactly how six lines in the first generation of this ledger came to \
             claim it falsely.\n  \
             Fix the gap with a root `pub use`, or replace the reason with what the \
             gap actually is:\n",
            unverifiable.len(),
            if unverifiable.len() == 1 {
                "entry claims"
            } else {
                "entries claim"
            },
            reference.revision,
        ));
        for (crate_name, key) in unverifiable {
            problems.push_str(&format!("  {crate_name}\t{key}\n"));
        }
    }

    if problems.is_empty() {
        let provenance = match pre_dates {
            Some(reference) => format!(
                ", `{PRE_DATES}` claims checked against `{}`",
                reference.revision
            ),
            None => format!(
                ", `{PRE_DATES}` claims UNCHECKED -- no reachable revision carries a \
                 ledger to compare against (set ERLY_REEXPORT_BASELINE_REF to one that does)"
            ),
        };
        eprintln!(
            "check-reexports: ok ({} gaps, all carried in the baseline{provenance})",
            gaps.len()
        );
        Ok(())
    } else {
        Err(problems)
    }
}

/// Pick the toolchain that can emit rustdoc JSON.
///
/// `ERLY_RUSTDOC_TOOLCHAIN` overrides; otherwise plain `nightly`.
/// rustdoc JSON is a nightly-only output format, so the pinned stable
/// toolchain in `rust-toolchain.toml` cannot produce it.
fn rustdoc_toolchain() -> Result<String, String> {
    let toolchain =
        std::env::var("ERLY_RUSTDOC_TOOLCHAIN").unwrap_or_else(|_| "nightly".to_string());
    let probe = Command::new("rustup")
        .args(["run", &toolchain, "rustdoc", "--version"])
        .output()
        .map_err(|e| format!("failed to spawn rustup (required for check-reexports): {e}"))?;
    if !probe.status.success() {
        return Err(format!(
            "the `{toolchain}` toolchain is not installed; rustdoc JSON is nightly-only.\n  \
             Install with: rustup toolchain install {toolchain} --profile minimal\n  \
             Or point the gate at a nightly you already have: \
             ERLY_RUSTDOC_TOOLCHAIN=nightly-YYYY-MM-DD cargo xtask check-reexports\n  \
             (rustup stderr: {})",
            String::from_utf8_lossy(&probe.stderr).trim()
        ));
    }
    Ok(toolchain)
}

/// Document every workspace library to JSON and return the output directory.
fn build_rustdoc_json(root: &Path, toolchain: &str) -> Result<PathBuf, String> {
    let target_dir = root.join(DOC_TARGET_DIR);
    let status = Command::new("cargo")
        .current_dir(root)
        // `--all-features`: without it the measured surface is whatever
        // the default feature set plus cargo's workspace feature
        // unification happens to turn on, which is an accident of who
        // depends on whom. `erly-otp-harness`'s `mock` feature is off by
        // default and `MockAdapter` -- the shared mock AGENTS.md makes
        // canonical for every phase-9.5 wrapper -- did not appear in its
        // JSON at all, while `erly-erldist`'s `test-helpers` did appear,
        // pulled in by another member. Feature-gated surface is still
        // surface; a consumer who turns the feature on gets handed the
        // same types.
        .args([
            "doc",
            "--workspace",
            "--no-deps",
            "--lib",
            "--all-features",
            "--quiet",
        ])
        // `RUSTUP_TOOLCHAIN` rather than the `+toolchain` argument: mise's
        // env export sets `RUSTUP_TOOLCHAIN` for this workspace, and an
        // inherited value would otherwise win over `rust-toolchain.toml`
        // and put a stable rustdoc back in the loop.
        .env("RUSTUP_TOOLCHAIN", toolchain)
        .env("RUSTDOCFLAGS", "-Zunstable-options --output-format json")
        .env("CARGO_TARGET_DIR", &target_dir)
        .status()
        .map_err(|e| format!("failed to spawn cargo doc under {toolchain}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "rustdoc JSON build failed (exit {}); re-run with\n  \
             RUSTUP_TOOLCHAIN={toolchain} RUSTDOCFLAGS='-Zunstable-options --output-format json' \
             CARGO_TARGET_DIR={} cargo doc --workspace --no-deps --lib --all-features\n  \
             to see the diagnostics",
            status.code().unwrap_or(-1),
            target_dir.display()
        ));
    }
    Ok(target_dir.join("doc"))
}

// -- the corpus -----------------------------------------------------------

/// Every workspace library's rustdoc JSON, parsed once, keyed by
/// underscored crate name.
///
/// One crate's JSON is enough to judge a *type*: rustdoc records a
/// foreign type's defining crate and definition path in `paths`, so the
/// mention resolves without leaving the file. It is not enough to judge
/// a re-exported *trait*. A trait's methods, associated types and
/// associated consts are ordinary items in the **defining** crate's
/// `index`, and nothing about them crosses into the re-exporting
/// crate's JSON -- which also carries `crate_id != 0` on everything
/// foreign, so even an inlined copy would be skipped. The result was a
/// blind spot that was total rather than partial: a trait declared in
/// the crate under analysis was fully checked, and a re-exported one
/// was checked not at all.
///
/// Loading the whole corpus up front closes it. A `use` whose target
/// `paths` says is a workspace trait is followed into that crate's
/// entry here, and its items are walked through the same [`type_refs`]
/// machinery the local surface uses.
///
/// The bridge between two crates' JSON is the **definition path**, not
/// the item id: ids are per-crate and mean nothing outside the file
/// they came from, while `paths` records the same
/// `erly_erldist::async_adapter::AsyncAdapter` on both sides.
#[derive(Default)]
struct Corpus {
    docs: HashMap<String, CrateDoc>,
}

struct CrateDoc {
    doc: Value,
    /// Definition path (`::`-joined) -> item id, for the items this
    /// crate defines. The reverse of `paths`, restricted to `crate_id
    /// == 0`, which is what a foreign crate's `paths` entry names.
    by_path: HashMap<String, String>,
}

impl Corpus {
    fn load(doc_dir: &Path, lib_crates: &HashMap<String, String>) -> Result<Self, String> {
        let mut docs = HashMap::new();
        for underscored in lib_crates.keys() {
            let json_path = doc_dir.join(format!("{underscored}.json"));
            if !json_path.exists() {
                // Skipping would read as "clean": the crate contributes no
                // measured gaps, so every baseline line it owns goes stale and
                // the gate instructs deleting entries that describe real gaps.
                // A library that did not document is a broken run, not a
                // partial result.
                return Err(format!(
                    "no rustdoc JSON at {} for workspace library `{underscored}`.\n  \
                     Every workspace library has to be measured -- skipping one would \
                     make its baseline entries look stale and the gate would tell you \
                     to delete them.\n  \
                     Re-run the doc build to see why it produced nothing:\n    \
                     RUSTDOCFLAGS='-Zunstable-options --output-format json' \
                     cargo doc --workspace --no-deps --lib --all-features",
                    json_path.display()
                ));
            }
            let text = std::fs::read_to_string(&json_path)
                .map_err(|e| format!("cannot read {}: {e}", json_path.display()))?;
            let doc: Value = serde_json::from_str(&text)
                .map_err(|e| format!("cannot parse {}: {e}", json_path.display()))?;
            docs.insert(underscored.clone(), CrateDoc::new(doc));
        }
        Ok(Self { docs })
    }
}

impl CrateDoc {
    fn new(doc: Value) -> Self {
        let mut by_path = HashMap::new();
        if let Some(paths) = doc.get("paths").and_then(Value::as_object) {
            for (id, p) in paths {
                if p.get("crate_id").and_then(Value::as_u64) != Some(0) {
                    continue;
                }
                let Some(segments) = p.get("path").and_then(Value::as_array) else {
                    continue;
                };
                let joined = segments
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("::");
                by_path.insert(joined, id.clone());
            }
        }
        Self { doc, by_path }
    }
}

// -- rustdoc JSON walk ----------------------------------------------------
//
// Only a handful of keys are touched, and every one is read defensively,
// so a rustdoc format bump does not have to be a code change here. The
// item ids are integers in the current format and were strings in older
// ones; `id_key` normalises both.

fn id_key(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Collect every item id that appears in *type* position under `node`,
/// paired with the path the signature spells it by.
///
/// The spelling matters because the rule is about what a consumer has to
/// write down, and that is the path rustdoc renders -- `system::SystemInfo`
/// where the source wrote that, `Term` where the source wrote that. rustdoc
/// preserves the source spelling in `path`, so the two can be told apart.
/// An entry with no `path` (older format drift) carries the empty string
/// and is judged against the root alone.
///
/// Two encodings carry an id, and both have to be walked:
///
/// - a named type is `{"resolved_path": {"id": N, ...}}`;
/// - a trait *named as a type* is `{"trait": {"id": N, ...}}`, which
///   rustdoc nests under `dyn_trait.traits[]` for `dyn Trait`, under
///   `impl_trait[].trait_bound` for `impl Trait` in argument or return
///   position, and under `qualified_path.trait` for an associated-type
///   projection (`<S as NodeSubstrate>::Error`, which is what a private
///   `type SubErr<S> = ...` alias expands to in a rendered signature).
///   `Arc<dyn erly_erldist::TrafficObserver>` is the shape that matters
///   most: a consumer cannot call the method at all without naming the
///   trait, so it is surface in exactly the same sense as a struct in a
///   field.
///
/// Only generics (`{"generic": "T"}`), primitives and literals drop out
/// without an id.
///
/// Reading `"trait"` is safe here because the callers hand this
/// function signature, field, alias and associated-type nodes plus the
/// *parameter list* of a public type definition and a public trait's
/// supertrait list -- never a free function's generics or a `where`
/// clause, where a `"trait"` key would be a bound the caller never
/// spells. Inside a signature the only ways a `"trait"` key can appear
/// are the three above, and all three are the trait standing in type
/// position. In a parameter list, a supertrait list or an associated
/// type's bounds it is a bound the *implementor* has to spell, which is
/// surface in the same sense.
fn type_refs(node: &Value, out: &mut BTreeSet<(String, String)>) {
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                if (k == "resolved_path" || k == "trait")
                    && let Some(id) = v.get("id").and_then(id_key)
                {
                    let spelling = v
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    out.insert((id, spelling));
                }
                type_refs(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                type_refs(v, out);
            }
        }
        _ => {}
    }
}

/// The item-id list of `module_id`, or `None` if it is not a module.
fn module_items<'a>(
    index: &'a serde_json::Map<String, Value>,
    module_id: &str,
) -> Option<&'a Vec<Value>> {
    index
        .get(module_id)
        .and_then(|it| it.get("inner"))
        .and_then(|i| i.get("module"))
        .and_then(|m| m.get("items"))
        .and_then(Value::as_array)
}

/// The crate's public module tree, in the two forms the check needs.
struct ModuleTree {
    /// What is nameable at each public module path, keyed by the path a
    /// consumer writes after the crate name (`""` for the root). An item
    /// is nameable in a module when that module lists it directly, or
    /// carries a `use` whose target it is.
    nameable: HashMap<String, HashSet<String>>,
    /// Every public module path each item is reachable at. A type
    /// defined in a private `error.rs` and `pub use`d at the root is
    /// reachable at `""`; one in a public `system` module and not
    /// re-exported is reachable at `"system"`; one that is both is
    /// reachable at both.
    reachable_at: HashMap<String, BTreeSet<String>>,
}

/// Walk the crate's public module tree.
///
/// Why the tree and not the root alone: the rule is that a consumer must
/// never have to *guess* where a type lives, and where they would start
/// guessing from is the path they reached the *mentioning item* by.
/// `erly_cluster::system::system_info` is only reachable inside `system`,
/// and its signature renders a bare `SystemInfoKey` that `system` itself
/// re-exports -- nothing is guessed at and no dependency is forced. The
/// root's `Session::system_info` spells `system::SystemInfoKey` in full
/// for the same reason, and that path resolves too.
///
/// This is not "a `pub use` anywhere clears the gap". `SupervisorClientError`
/// is re-exported at the root, so a consumer meets
/// `UnexpectedReply { term: TermDescription }` at the root, where a bare
/// `TermDescription` has to resolve -- a `pub use` in `error.rs` does not
/// clear it. When an item is reachable at several paths the check is
/// universal, not existential: every one of them has to work, because
/// the consumer may have arrived by any.
fn module_tree(index: &serde_json::Map<String, Value>, root_id: &str) -> ModuleTree {
    let mut nameable: HashMap<String, HashSet<String>> = HashMap::new();
    let mut reachable_at: HashMap<String, BTreeSet<String>> = HashMap::new();
    // (module path, module id). `seen` gates re-entry so a cyclic
    // `pub use` of a module cannot loop.
    let mut queue = vec![(String::new(), root_id.to_string())];
    let mut seen: HashSet<String> = HashSet::new();
    while let Some((path, id)) = queue.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(items) = module_items(index, &id) else {
            continue;
        };
        let entry = nameable.entry(path.clone()).or_default();
        let mut children: Vec<(String, String)> = Vec::new();
        for item in items {
            let Some(item_id) = id_key(item) else {
                continue;
            };
            // A foreign item rustdoc inlined here is nameable as itself;
            // anything else is nameable through its `use`.
            let target = index
                .get(&item_id)
                .and_then(|it| it.get("inner"))
                .and_then(|i| i.get("use"))
                .and_then(|u| u.get("id"))
                .and_then(id_key);
            if let Some(target) = &target {
                entry.insert(target.clone());
                reachable_at
                    .entry(target.clone())
                    .or_default()
                    .insert(path.clone());
            }
            entry.insert(item_id.clone());
            reachable_at
                .entry(item_id.clone())
                .or_default()
                .insert(path.clone());
            // Descend into submodules, following a `pub use` of a module
            // under the name it is re-exported as.
            let child_id = target.clone().unwrap_or_else(|| item_id.clone());
            if module_items(index, &child_id).is_some()
                && let Some(name) = index
                    .get(&item_id)
                    .and_then(|it| it.get("name"))
                    .and_then(Value::as_str)
            {
                let child_path = if path.is_empty() {
                    name.to_string()
                } else {
                    format!("{path}::{name}")
                };
                children.push((child_path, child_id));
            }
        }
        queue.extend(children);
    }
    ModuleTree {
        nameable,
        reachable_at,
    }
}

/// Whether `id`, spelled `spelling` in a signature the consumer reaches
/// at every path in `anchors`, is nameable from all of them.
///
/// A bare name (`Term`) has to be nameable in the anchor module itself.
/// A qualified one (`system::SystemInfo`) has to be in the module it
/// names, tried both relative to the anchor and from the crate root --
/// rustdoc prints the spelling the source wrote, and the source wrote it
/// relative to wherever it was defined, which is not always where the
/// item is reached. `crate::` and `self::` prefixes strip to the root.
/// A `super::`-relative spelling cannot be resolved without knowing the
/// defining module, so only the root candidate applies; there are none
/// in the workspace today, and reporting a gap is the safe direction.
fn nameable_as_spelled(
    tree: &ModuleTree,
    anchors: &BTreeSet<String>,
    id: &str,
    spelling: &str,
) -> bool {
    let has = |module: &str| {
        tree.nameable
            .get(module)
            .is_some_and(|items| items.contains(id))
    };
    let prefix = match spelling.rsplit_once("::") {
        None => None,
        Some((prefix, _)) => {
            let prefix = prefix
                .strip_prefix("crate::")
                .or_else(|| prefix.strip_prefix("self::"))
                .unwrap_or(prefix);
            Some(match prefix {
                "crate" | "self" => "",
                other => other,
            })
        }
    };
    anchors.iter().all(|anchor| match prefix {
        None => has(anchor),
        Some(prefix) if anchor.is_empty() || prefix.is_empty() => has(prefix),
        Some(prefix) => has(prefix) || has(&format!("{anchor}::{prefix}")),
    })
}

fn analyse_crate(
    crate_name: &str,
    doc: &Value,
    lib_crates: &HashMap<String, String>,
    corpus: &Corpus,
) -> Result<Vec<Gap>, String> {
    let index = doc
        .get("index")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `index` object")?;
    let paths = doc
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `paths` object")?;
    let external = doc
        .get("external_crates")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `external_crates` object")?;

    // Methods that belong to a trait impl. Their signatures are dictated
    // by the trait, and a consumer reaches them without naming the types,
    // so they are not counted as "surface the consumer must spell".
    let mut trait_impl_methods: HashSet<String> = HashSet::new();
    // Parent of each field / variant id, for readable diagnostics.
    let mut owner: HashMap<String, String> = HashMap::new();

    // The public module tree: what is nameable where, and where each
    // item is reachable from. See [`module_tree`] for why the root is
    // not the only entry.
    let root_id = doc
        .get("root")
        .and_then(id_key)
        .ok_or("rustdoc JSON has no `root` id")?;
    if module_items(index, &root_id).is_none() {
        return Err("rustdoc JSON `root` does not name a module item".into());
    }
    let tree = module_tree(index, &root_id);
    // The type a mention belongs to, for items that are not themselves
    // module entries: a field belongs to its struct or variant, an
    // inherent method to the type it is implemented on. Those are the
    // items a consumer actually reaches a path to.
    let mut anchor_of: HashMap<String, String> = HashMap::new();
    for (id, item) in index.iter() {
        let inner = item.get("inner").unwrap_or(&Value::Null);
        if let Some(imp) = inner.get("impl")
            && imp.get("trait").unwrap_or(&Value::Null).is_null()
            && let Some(for_id) = imp
                .get("for")
                .and_then(|f| f.get("resolved_path"))
                .and_then(|p| p.get("id"))
                .and_then(id_key)
        {
            for m in imp
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(k) = id_key(m) {
                    anchor_of.insert(k, for_id.clone());
                }
            }
        }
        for key in ["struct", "variant", "enum", "union", "trait"] {
            let Some(body) = inner.get(key) else { continue };
            let children: Vec<String> = match key {
                "struct" | "variant" => struct_field_ids(body.get("kind").unwrap_or(&Value::Null)),
                "enum" => body
                    .get("variants")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(id_key)
                    .collect(),
                _ => body
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(id_key)
                    .collect(),
            };
            for child in children {
                anchor_of.insert(child, id.clone());
            }
        }
    }
    // A variant's fields anchor on the enum, not the variant: the
    // consumer names the enum and matches the variant through it.
    let resolve_anchor = |mut id: String| -> String {
        for _ in 0..8 {
            match anchor_of.get(&id) {
                Some(next) if *next != id => id = next.clone(),
                _ => break,
            }
        }
        id
    };
    let root_only: BTreeSet<String> = BTreeSet::from([String::new()]);
    let nameable = tree.nameable.get("").cloned().unwrap_or_default();

    for item in index.values() {
        let inner = item.get("inner").unwrap_or(&Value::Null);
        if let Some(u) = inner.get("use") {
            // A glob re-export would need its target module expanded; the
            // workspace has none today, so refusing to guess is honest.
            if u.get("is_glob").and_then(Value::as_bool) == Some(true) {
                return Err(format!(
                    "glob re-export `{}` is not modelled by this check",
                    u.get("source").and_then(Value::as_str).unwrap_or("?")
                ));
            }
        }
        if let Some(imp) = inner.get("impl") {
            let is_trait_impl = !imp.get("trait").unwrap_or(&Value::Null).is_null();
            if is_trait_impl {
                for m in imp
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(k) = id_key(m) {
                        trait_impl_methods.insert(k);
                    }
                }
            }
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or("_");
        if let Some(e) = inner.get("enum") {
            for v in e
                .get("variants")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(k) = id_key(v) {
                    owner.insert(k, name.to_string());
                }
            }
        }
        if let Some(s) = inner.get("struct") {
            for f in struct_field_ids(s.get("kind").unwrap_or(&Value::Null)) {
                owner.insert(f, name.to_string());
            }
        }
        if let Some(v) = inner.get("variant") {
            for f in struct_field_ids(v.get("kind").unwrap_or(&Value::Null)) {
                owner.insert(f, name.to_string());
            }
        }
    }
    // Variant fields read better as `Enum::Variant`; fold the enum name in
    // once every variant's own owner is known.
    let variant_owner: Vec<(String, String)> = index
        .iter()
        .filter(|(_, it)| it.get("inner").and_then(|i| i.get("variant")).is_some())
        .filter_map(|(id, it)| {
            let vname = it.get("name").and_then(Value::as_str)?;
            let ename = owner.get(id)?;
            Some((id.clone(), format!("{ename}::{vname}")))
        })
        .collect();
    for (id, qualified) in variant_owner {
        let fields = index
            .get(&id)
            .and_then(|it| it.get("inner"))
            .and_then(|i| i.get("variant"))
            .map(|v| struct_field_ids(v.get("kind").unwrap_or(&Value::Null)))
            .unwrap_or_default();
        for f in fields {
            owner.insert(f, qualified.clone());
        }
        owner.insert(id, qualified);
    }

    // Resolve an item id to `(ledger key, definition path)` when it is
    // owned by another workspace crate, and `None` otherwise.
    let foreign = |id: &str| workspace_key(paths, external, lib_crates, None, id);

    // The same question the id-space check asks, in the one space that
    // survives a crate boundary. Item ids are per-crate, so a mention
    // read out of a *foreign* trait's definition cannot be compared
    // against `tree.nameable` at all; ledger keys can, and they are what
    // the missing `pub use` would spell anyway.
    let mut nameable_keys: HashMap<String, HashSet<String>> = HashMap::new();
    for (module, ids) in &tree.nameable {
        let entry = nameable_keys.entry(module.clone()).or_default();
        for id in ids {
            if let Some((key, _)) = foreign(id) {
                entry.insert(key);
            }
        }
    }

    let mut gaps: BTreeMap<String, Gap> = BTreeMap::new();
    // Two distinct types with the same name in the same defining crate
    // (`erly_etf::a::Foo` and `erly_etf::b::Foo`) collapse onto one
    // ledger key, and one ledger line cannot carry two verdicts. There
    // are none today; if one appears, say so rather than silently drop
    // the second.
    let mut key_collisions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut record =
        |ids: BTreeSet<(String, String)>, anchors: &BTreeSet<String>, site: String, loc: String| {
            for (id, spelling) in ids {
                if nameable.contains(&id) || nameable_as_spelled(&tree, anchors, &id, &spelling) {
                    continue;
                }
                let Some((key, full_path)) = foreign(&id) else {
                    continue;
                };
                insert_gap(
                    &mut gaps,
                    &mut key_collisions,
                    crate_name,
                    key,
                    full_path,
                    &site,
                    &loc,
                );
            }
        };

    for (id, item) in index {
        if item.get("crate_id").and_then(Value::as_u64) != Some(0) {
            continue;
        }
        let inner = item.get("inner").unwrap_or(&Value::Null);
        let name = item.get("name").and_then(Value::as_str).unwrap_or("_");
        let loc = span_of(item);
        let mut refs = BTreeSet::new();
        // Where a consumer can reach this mention from. An item the
        // module tree never lists is only reachable through something
        // that is; falling back to the root is the strict reading.
        let anchors = tree
            .reachable_at
            .get(&resolve_anchor(id.clone()))
            .unwrap_or(&root_only);

        let site = if let Some(f) = inner.get("function") {
            if trait_impl_methods.contains(id) {
                continue;
            }
            let sig = f.get("sig").unwrap_or(&Value::Null);
            for input in sig
                .get("inputs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // Each input is `[name, Type]`; the name never carries a
                // resolved path, so scanning the pair is harmless.
                type_refs(input, &mut refs);
            }
            if let Some(out) = sig.get("output") {
                type_refs(out, &mut refs);
            }
            format!("fn {name}")
        } else if let Some(f) = inner.get("struct_field") {
            type_refs(f, &mut refs);
            match owner.get(id) {
                Some(parent) => format!("{parent} field `{name}`"),
                None => format!("field `{name}`"),
            }
        } else if let Some(a) = inner.get("type_alias") {
            type_refs(a.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("type {name}")
        } else if let Some(c) = inner.get("constant").or_else(|| inner.get("assoc_const")) {
            // rustdoc splits consts across two keys: `constant` for a free
            // one, `assoc_const` for one in an `impl` or `trait` body. Both
            // spell a type the reader of `Type::NAME` has to be able to
            // name -- `erly-cluster`'s
            // `pub const DEFAULT: &'static [erly_process_info::Item]` is
            // the in-tree instance, and reading only `constant` never saw
            // it.
            type_refs(c.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("const {name}")
        } else if let Some(s) = inner.get("static") {
            type_refs(s.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("static {name}")
        } else if let Some(a) = inner.get("assoc_type") {
            // The default (`type Foo = Bar;`) and the bounds
            // (`type Foo: Bar;`) are both surface: an implementor has to
            // satisfy the bound, so it has to be able to spell it.
            if let Some(t) = a.get("type") {
                type_refs(t, &mut refs);
            }
            if let Some(b) = a.get("bounds") {
                type_refs(b, &mut refs);
            }
            format!("associated type {name}")
        } else if let Some((keyword, params, supertraits)) = type_own_bounds(inner) {
            // A trait carries two lists, and they read differently in a
            // diagnostic, so each is recorded under its own site.
            if let Some(supers) = supertraits {
                let mut super_refs = BTreeSet::new();
                type_refs(supers, &mut super_refs);
                record(
                    super_refs,
                    anchors,
                    format!("trait {name} supertraits"),
                    loc.clone(),
                );
            }
            type_refs(params, &mut refs);
            format!("{keyword} {name} generic parameters")
        } else {
            continue;
        };

        record(refs, anchors, site, loc);
    }

    // Re-exported foreign traits, depth 1.
    //
    // `pub use erly_erldist::AsyncAdapter;` is an authoring surface: to
    // write `impl AsyncAdapter for T` a consumer has to spell every type
    // the trait's methods, associated items and bounds mention, and it
    // has only this crate to spell them from. Those items are in
    // erly-erldist's index, never this one, so everything above this
    // point walked straight past them.
    //
    // **Depth 1 is the policy.** If one of those mentions is itself a
    // workspace trait, it is recorded as a name this crate owes and the
    // walk stops. Recursing would attribute the second trait's entire
    // surface to a crate that mentions only the first, and the fix for
    // the second trait is the same `pub use` at whichever crate does
    // re-export it. The shape that motivated the check -- an implementor
    // who cannot name `EnqueueError` -- lives entirely at depth 1.
    for item in index.values() {
        let Some(u) = item.get("inner").and_then(|i| i.get("use")) else {
            continue;
        };
        let Some(target) = u.get("id").and_then(id_key) else {
            continue;
        };
        // Only a `use` the public module tree actually reached. One
        // rustdoc kept but no public module lists does not make the
        // trait nameable, so it is not an authoring surface either.
        let Some(anchors) = tree.reachable_at.get(&target) else {
            continue;
        };
        let Some(p) = paths.get(&target) else {
            continue;
        };
        if p.get("kind").and_then(Value::as_str) != Some("trait") {
            continue;
        }
        // A trait this crate defines is already fully walked above: its
        // methods are ordinary `function` items in this same index.
        let Some(crate_id) = p.get("crate_id").and_then(Value::as_u64) else {
            continue;
        };
        if crate_id == 0 {
            continue;
        }
        let Some(defining) = external
            .get(&crate_id.to_string())
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        // Not a workspace library: a consumer taking a `tokio` or
        // `if_addrs` dependency to implement `AsyncRead` is ordinary.
        let Some(source) = corpus.docs.get(defining) else {
            continue;
        };
        let Some(full_path) = p.get("path").and_then(Value::as_array).map(|segs| {
            segs.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("::")
        }) else {
            continue;
        };
        let Some(trait_id) = source.by_path.get(&full_path) else {
            continue;
        };
        let (Some(src_paths), Some(src_external)) = (
            source.doc.get("paths").and_then(Value::as_object),
            source.doc.get("external_crates").and_then(Value::as_object),
        ) else {
            return Err(format!(
                "rustdoc JSON for `{defining}` has no `paths` / `external_crates` object"
            ));
        };
        for mention in trait_surface_refs(&source.doc, trait_id) {
            for (id, _spelling) in mention.refs {
                // The spelling rustdoc recorded is the one *the defining
                // crate's* source wrote, resolved in its module tree; it
                // says nothing about what resolves here. The obligation
                // is a bare name at every module this crate makes the
                // trait reachable from.
                let Some((key, definition)) = workspace_key(
                    src_paths,
                    src_external,
                    lib_crates,
                    Some(defining),
                    id.as_str(),
                ) else {
                    continue;
                };
                if anchors.iter().all(|anchor| {
                    nameable_keys
                        .get(anchor)
                        .is_some_and(|keys| keys.contains(&key))
                }) {
                    continue;
                }
                insert_gap(
                    &mut gaps,
                    &mut key_collisions,
                    crate_name,
                    key,
                    definition,
                    &mention.site,
                    &mention.loc,
                );
            }
        }
    }

    if let Some((a, b)) = key_collisions.iter().next() {
        return Err(format!(
            "two types collapse onto one ledger key: `{a}` and `{b}`.\n  \
             The ledger keys a gap by `<crate>::<Type>`, which cannot tell these \
             apart, so one of them would be silently dropped.\n  \
             Widen the key to include enough of the definition path to \
             disambiguate before carrying either in the baseline."
        ));
    }

    Ok(gaps.into_values().collect())
}

/// One part of a re-exported trait's definition: the type ids it
/// mentions, plus the site and location to report them at.
struct TraitMention {
    /// `(item id, spelling)` pairs in the **defining** crate's id space.
    refs: BTreeSet<(String, String)>,
    site: String,
    loc: String,
}

/// Everything a trait's own definition puts on an implementor -- one
/// [`TraitMention`] per part of the trait, so the diagnostic can point at
/// the method rather than at the trait.
///
/// The ids are in `doc`'s id space, which is the **defining** crate's;
/// the caller resolves them with that crate's `paths`. The parts are the
/// same five the module-level doc lists, read out of the trait item
/// rather than out of the index: supertraits, the trait's own generic
/// parameters, method signatures, associated types (default and
/// bounds), and associated consts.
///
/// A method's *own* generic parameters stay out, matching the rule for
/// free functions: the implementor writes the parameter, not a name for
/// its bound. The bound would only be spellable surface if the trait
/// itself named it, which is what the supertrait and associated-type
/// cases already cover.
fn trait_surface_refs(doc: &Value, trait_id: &str) -> Vec<TraitMention> {
    let Some(index) = doc.get("index").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(item) = index.get(trait_id) else {
        return Vec::new();
    };
    let Some(body) = item.get("inner").and_then(|i| i.get("trait")) else {
        return Vec::new();
    };
    let name = item.get("name").and_then(Value::as_str).unwrap_or("_");
    let mut out: Vec<TraitMention> = Vec::new();
    let mut push = |node: Option<&Value>, site: String, loc: String| {
        let Some(node) = node else { return };
        let mut refs = BTreeSet::new();
        type_refs(node, &mut refs);
        if !refs.is_empty() {
            out.push(TraitMention { refs, site, loc });
        }
    };

    let trait_loc = span_of(item);
    push(
        body.get("bounds"),
        format!("re-exported trait {name} supertraits"),
        trait_loc.clone(),
    );
    push(
        body.get("generics").and_then(|g| g.get("params")),
        format!("re-exported trait {name} generic parameters"),
        trait_loc,
    );

    for member in body
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(m) = id_key(member).and_then(|k| index.get(&k)) else {
            continue;
        };
        let inner = m.get("inner").unwrap_or(&Value::Null);
        let mname = m.get("name").and_then(Value::as_str).unwrap_or("_");
        let loc = span_of(m);
        if let Some(f) = inner.get("function") {
            let sig = f.get("sig").unwrap_or(&Value::Null);
            let site = format!("re-exported trait {name} fn {mname}");
            push(sig.get("inputs"), site.clone(), loc.clone());
            push(sig.get("output"), site, loc);
        } else if let Some(a) = inner.get("assoc_type") {
            let site = format!("re-exported trait {name} associated type {mname}");
            push(a.get("type"), site.clone(), loc.clone());
            push(a.get("bounds"), site, loc);
        } else if let Some(c) = inner.get("assoc_const") {
            push(
                c.get("type"),
                format!("re-exported trait {name} const {mname}"),
                loc,
            );
        }
    }
    out
}

/// Resolve an item id to `(ledger key, definition path)` when it is
/// owned by a workspace library, and `None` otherwise.
///
/// `own` names the crate whose JSON `paths` and `external` came out of,
/// in underscored form, and is what makes this usable on a *foreign*
/// crate's index. Inside `erly-erldist`'s own JSON, `DistEvent` carries
/// `crate_id == 0`; read from `erly-erldist-tokio`'s point of view --
/// which is the question the trait walk asks -- it is still a type owned
/// by another crate and still needs a name. Passing `None` keeps the
/// original reading, where `crate_id == 0` is the crate under analysis
/// and can never be a gap.
fn workspace_key(
    paths: &serde_json::Map<String, Value>,
    external: &serde_json::Map<String, Value>,
    lib_crates: &HashMap<String, String>,
    own: Option<&str>,
    id: &str,
) -> Option<(String, String)> {
    let p = paths.get(id)?;
    let crate_id = p.get("crate_id")?.as_u64()?;
    let defining = match crate_id {
        0 => own?,
        n => external.get(&n.to_string())?.get("name")?.as_str()?,
    };
    if !lib_crates.contains_key(defining) {
        return None;
    }
    let segments: Vec<&str> = p
        .get("path")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let last = segments.last()?;
    Some((format!("{defining}::{last}"), segments.join("::")))
}

/// Record one gap, keeping the first site that reached a given ledger
/// key and noting any two definitions that collapse onto it.
fn insert_gap(
    gaps: &mut BTreeMap<String, Gap>,
    key_collisions: &mut BTreeSet<(String, String)>,
    crate_name: &str,
    key: String,
    full_path: String,
    site: &str,
    loc: &str,
) {
    match gaps.get(&key) {
        Some(seen) if seen.full_path != full_path => {
            key_collisions.insert((seen.full_path.clone(), full_path));
        }
        Some(_) => {}
        None => {
            gaps.insert(
                key.clone(),
                Gap {
                    crate_name: crate_name.to_string(),
                    key,
                    full_path,
                    site: site.to_string(),
                    loc: loc.to_string(),
                },
            );
        }
    }
}

/// The bounds a public type definition imposes *on its own declaration*:
/// its generic parameter list, plus a trait's supertrait list. Returns
/// the keyword to print alongside them.
///
/// A caller who wants to name `FleetSession<'_, A>` -- store it in a
/// struct, return it, write a helper over it -- has to satisfy `A:
/// Adapter`, and so has to be able to spell `Adapter`. That makes a
/// type's own parameters surface in the same sense as its fields.
///
/// Supertraits are the same obligation one step over: nobody can write
/// `impl Foo for X` for `pub trait Foo: erly_erldist::Adapter` without
/// naming `Adapter`. rustdoc puts them in `trait.bounds`, a sibling of
/// `trait.generics`, so reading only the parameter list never saw them.
/// There are none over a workspace crate today -- every supertrait in
/// the workspace is `Send` / `Sync` / `Read` / `Write` / `Sized` /
/// `Error` -- but the key was simply unread, which is a blind spot
/// rather than a clean result.
///
/// `where` predicates are deliberately excluded, as are free-function
/// generics: a function's caller passes a concrete argument and never
/// writes the bound down.
fn type_own_bounds(inner: &Value) -> Option<(&'static str, &Value, Option<&Value>)> {
    for keyword in ["struct", "enum", "union", "trait"] {
        let Some(body) = inner.get(keyword) else {
            continue;
        };
        if let Some(params) = body.get("generics").and_then(|g| g.get("params")) {
            return Some((keyword, params, body.get("bounds")));
        }
    }
    None
}

/// Field ids of a struct-or-variant `kind` node, in either the tuple or
/// the named-field shape. A `None` entry in a tuple marks a stripped
/// (private) field and carries no id.
fn struct_field_ids(kind: &Value) -> Vec<String> {
    if let Some(t) = kind.get("tuple").and_then(Value::as_array) {
        return t.iter().filter_map(id_key).collect();
    }
    if let Some(p) = kind.get("plain").or_else(|| kind.get("struct")) {
        return p
            .get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(id_key)
            .collect();
    }
    Vec::new()
}

fn span_of(item: &Value) -> String {
    let Some(span) = item.get("span") else {
        return "?".into();
    };
    let file = span.get("filename").and_then(Value::as_str).unwrap_or("?");
    let line = span
        .get("begin")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_u64)
        .unwrap_or(0);
    format!("{file}:{line}")
}

// -- baseline -------------------------------------------------------------

/// Parse the ledger into `(crate, type key) -> reason`.
///
/// Format is one entry per line, tab- or whitespace-separated:
///
/// ```text
/// erly-anchor    erly_symbols::NodeName    todo: pre-dates the gate
/// ```
///
/// A line whose first non-blank character is `#` is a comment; blank
/// lines are ignored. `#` is *not* stripped mid-line -- reasons are free
/// text and a reason may legitimately contain one.
fn load_baseline(path: &Path) -> Result<BTreeMap<(String, String), String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(crate_name), Some(key)) = (parts.next(), parts.next()) else {
            return Err(format!(
                "{}:{}: expected `<crate> <crate::Type> <reason>`, got `{line}`",
                path.display(),
                n + 1
            ));
        };
        let reason = parts.collect::<Vec<_>>().join(" ");
        if reason.is_empty() {
            return Err(format!(
                "{}:{}: baseline entry `{crate_name} {key}` has no reason; \
                 an exemption has to be written down, not inferred",
                path.display(),
                n + 1
            ));
        }
        // Two lines for one `(crate, key)` cannot both be honoured: the
        // second silently wins and its predecessor's reason -- possibly a
        // real exemption, possibly a `todo:` someone was tracking -- is
        // gone from the map while still sitting in the file, where review
        // reads it. `analyse_crate` already fails loud when two *types*
        // collapse onto one ledger key, on exactly this principle; the
        // ledger's own parser was the one place that quietly collapsed.
        if let Some(prior) = out.insert((crate_name.to_string(), key.to_string()), reason) {
            return Err(format!(
                "{}:{}: duplicate ledger entry for `{crate_name} {key}`.\n  \
                 An earlier line already carries a reason for it (`{prior}`), and one \
                 gap cannot hold two verdicts -- the later line would silently win.\n  \
                 Delete one, or merge the two reasons into a single line.",
                path.display(),
                n + 1
            ));
        }
    }
    Ok(out)
}

/// Does `reason` spell `marker`, ignoring case, whitespace and hyphens?
///
/// `load_baseline` splits on whitespace and rejoins with single spaces,
/// so a reason is already collapsed -- but `todo: unreviewed` and
/// `todo:unreviewed` are two *different* collapsed strings, and only the
/// second was rejected. A hand-typed space defeated the check. The
/// markers are a fixed vocabulary the gate acts on, not free text, so
/// they are compared with case, whitespace and hyphens removed:
/// `todo:pre-dates-the-gate` and `todo: pre dates the gate` are the same
/// claim and get the same treatment. Anything with extra words is not a
/// marker and falls through to review, which is where free text belongs.
fn is_marker(reason: &str, marker: &str) -> bool {
    let strip = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .flat_map(char::to_lowercase)
            .collect()
    };
    strip(reason) == strip(marker)
}

/// The ledger as of the revision a `todo:pre-dates-the-gate` claim is
/// implicitly about, with the revision named for the diagnostic.
struct PreDatesReference {
    revision: String,
    keys: BTreeSet<(String, String)>,
}

/// Read the ledger out of a git revision, if that revision has one.
///
/// `Ok(None)` means the revision resolves but carries no ledger, or does
/// not resolve at all -- both are "no reference available", neither is
/// an error in the gate's own terms.
fn baseline_at(root: &Path, revision: &str) -> Option<BTreeSet<(String, String)>> {
    let out = Command::new("git")
        .current_dir(root)
        .args(["show", &format!("{revision}:{BASELINE_PATH}")])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                Some((parts.next()?.to_string(), parts.next()?.to_string()))
            })
            .collect(),
    )
}

/// Pick the revision to measure `todo:pre-dates-the-gate` claims against.
///
/// The claim is by construction a claim about the *integration branch*,
/// never about the worktree you are standing on -- which is exactly how
/// six lines in the first generation of this ledger came to record gaps
/// that an unmerged same-batch commit had just introduced. Checking it
/// needs no rustdoc and no judgement: the `(crate, key)` either appears
/// in the integration branch's committed ledger or it does not.
///
/// `origin/main` first, because that is what "already landed" means once
/// the work is published. `main` second, because this workspace runs long
/// unpushed batches in per-agent worktrees, where `origin/main` can
/// predate the ledger entirely and `main` is the branch point that
/// matters. `ERLY_REEXPORT_BASELINE_REF` overrides both.
///
/// Working *directly on* the integration branch makes the check vacuous
/// -- the reference is your own HEAD. That is a real limit and it is
/// stated in the output rather than papered over; the branch-per-chunk
/// flow is where the check bites.
fn pre_dates_reference(root: &Path) -> Option<PreDatesReference> {
    let candidates: Vec<String> = match std::env::var("ERLY_REEXPORT_BASELINE_REF") {
        Ok(r) => vec![r],
        Err(_) => vec!["origin/main".to_string(), "main".to_string()],
    };
    for revision in candidates {
        if let Some(keys) = baseline_at(root, &revision) {
            return Some(PreDatesReference { revision, keys });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Where a crate's `pub use erly_etf::TermDescription;` sits.
    #[derive(Clone, Copy, PartialEq)]
    enum Reexport {
        /// No re-export at all.
        None,
        /// At the crate root -- what clears the gap.
        Root,
        /// In a public `error` module, while the signature still renders
        /// a bare `TermDescription`. Does not clear it: the consumer
        /// reading that signature has nothing pointing them at
        /// `erly_demo::error::`.
        Submodule,
        /// In a public `error` module, with the signature spelling
        /// `error::TermDescription`. Clears it -- the path the consumer
        /// is already reading is a path that resolves.
        SubmoduleSpelled,
    }

    /// A crate that mentions a foreign type in an enum-variant field and
    /// does not re-export it is a gap; the same crate with the `pub use`
    /// at its root is clean. The cases differ only by the `use` item,
    /// where it sits, and how the field's type is spelled -- which is
    /// exactly the distinction the gate draws.
    fn fixture(reexport: Reexport) -> Value {
        let root_items = match reexport {
            Reexport::Root => json!([1, 4]),
            Reexport::Submodule | Reexport::SubmoduleSpelled => json!([1, 5]),
            Reexport::None => json!([1]),
        };
        let spelling = match reexport {
            Reexport::SubmoduleSpelled => "error::TermDescription",
            _ => "TermDescription",
        };
        let mut index = json!({
            "0": {
                "id": 0, "crate_id": 0, "name": "erly_demo",
                "span": {"filename": "src/lib.rs", "begin": [1, 0]},
                "inner": {"module": {"is_crate": true, "items": root_items,
                                     "is_stripped": false}}
            },
            "1": {
                "id": 1, "crate_id": 0, "name": "DemoError",
                "span": {"filename": "src/error.rs", "begin": [7, 0]},
                "inner": {"enum": {"variants": [2], "has_stripped_variants": false}}
            },
            "2": {
                "id": 2, "crate_id": 0, "name": "UnexpectedReply",
                "span": {"filename": "src/error.rs", "begin": [9, 4]},
                "inner": {"variant": {"kind": {"struct": {"fields": [3], "has_stripped_fields": false}}}}
            },
            "3": {
                "id": 3, "crate_id": 0, "name": "term",
                "span": {"filename": "src/error.rs", "begin": [10, 8]},
                "inner": {"struct_field": {"resolved_path": {"id": 9, "path": spelling, "args": null}}}
            }
        });
        if reexport != Reexport::None {
            index.as_object_mut().unwrap().insert(
                "4".into(),
                json!({
                    "id": 4, "crate_id": 0, "name": null,
                    "span": null,
                    "inner": {"use": {"source": "erly_etf::TermDescription",
                                      "name": "TermDescription", "id": 9, "is_glob": false}}
                }),
            );
        }
        if matches!(reexport, Reexport::Submodule | Reexport::SubmoduleSpelled) {
            index.as_object_mut().unwrap().insert(
                "5".into(),
                json!({
                    "id": 5, "crate_id": 0, "name": "error",
                    "span": {"filename": "src/error.rs", "begin": [1, 0]},
                    "inner": {"module": {"is_crate": false, "items": [4],
                                         "is_stripped": false}}
                }),
            );
        }
        json!({
            "root": 0,
            "index": index,
            "paths": {
                "1": {"crate_id": 0, "path": ["erly_demo", "DemoError"], "kind": "enum"},
                "9": {"crate_id": 3, "path": ["erly_etf", "term_shape", "TermDescription"],
                      "kind": "struct"}
            },
            "external_crates": {"3": {"name": "erly_etf"}}
        })
    }

    /// Most cases are about one crate's own surface, where the corpus is
    /// not consulted at all; the re-exported-trait cases build one
    /// explicitly.
    fn analyse(
        crate_name: &str,
        doc: &Value,
        libs: &HashMap<String, String>,
    ) -> Result<Vec<Gap>, String> {
        analyse_crate(crate_name, doc, libs, &Corpus::default())
    }

    fn libs() -> HashMap<String, String> {
        HashMap::from([
            ("erly_demo".to_string(), "erly-demo".to_string()),
            ("erly_etf".to_string(), "erly-etf".to_string()),
            ("erly_symbols".to_string(), "erly-symbols".to_string()),
        ])
    }

    #[test]
    fn flags_a_variant_field_naming_an_unexported_foreign_type() {
        let gaps = analyse("erly-demo", &fixture(Reexport::None), &libs()).unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].key, "erly_etf::TermDescription");
        assert_eq!(gaps[0].full_path, "erly_etf::term_shape::TermDescription");
        assert_eq!(gaps[0].site, "DemoError::UnexpectedReply field `term`");
        assert_eq!(gaps[0].loc, "src/error.rs:10");
    }

    #[test]
    fn a_root_pub_use_clears_the_gap() {
        let gaps = analyse("erly-demo", &fixture(Reexport::Root), &libs()).unwrap();
        assert!(gaps.is_empty(), "expected no gaps, got {gaps:?}");
    }

    /// A submodule `pub use` under a signature that renders the bare
    /// name is still a gap. This is the `TermDescription`-in-`error.rs`
    /// shape `AGENTS.md` carries in three separate pitfall entries: the
    /// consumer reads `UnexpectedReply { term: TermDescription }` and
    /// has nothing telling them to go looking in `error::`.
    #[test]
    fn a_submodule_pub_use_does_not_clear_the_gap() {
        let gaps = analyse("erly-demo", &fixture(Reexport::Submodule), &libs()).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_etf::TermDescription");
    }

    /// The same submodule `pub use`, under a signature that spells
    /// `error::TermDescription`, does clear it. Nothing is guessed at
    /// and no dependency is forced -- the path the consumer is reading
    /// is a path that resolves. This is `erly-cluster`'s domain-module
    /// layout, where the root's own signatures print `system::SystemInfo`
    /// and `code::ModuleEntry`; demanding a flat root alias there would
    /// give the crate two names for one type.
    #[test]
    fn a_submodule_pub_use_the_signature_spells_clears_the_gap() {
        let gaps = analyse("erly-demo", &fixture(Reexport::SubmoduleSpelled), &libs()).unwrap();
        assert!(gaps.is_empty(), "expected no gaps, got {gaps:?}");
    }

    /// Spelling a module that does not re-export the type does not
    /// clear it either -- the check resolves the path rather than
    /// accepting any qualification as proof of intent.
    #[test]
    fn a_spelled_module_that_does_not_export_it_is_still_a_gap() {
        let mut doc = fixture(Reexport::SubmoduleSpelled);
        // Empty the `error` module: the spelling still says
        // `error::TermDescription`, but nothing lives there now.
        doc["index"]["5"]["inner"]["module"]["items"] = json!([]);
        let gaps = analyse("erly-demo", &doc, &libs()).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_etf::TermDescription");
    }

    /// `Arc<dyn erly_erldist::TrafficObserver>` in argument position:
    /// rustdoc puts the id under `dyn_trait.traits[].trait`, not under
    /// `resolved_path`, and a consumer cannot call the method at all
    /// without naming the trait.
    #[test]
    fn a_dyn_trait_argument_is_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": null,
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "set_traffic_observer",
                      "span": {"filename": "src/connection.rs", "begin": [103, 4]},
                      "inner": {"function": {"sig": {
                          "inputs": [["observer", {"resolved_path": {"path": "Arc", "id": 80,
                              "args": {"angle_bracketed": {"args": [{"type": {"dyn_trait": {
                                  "traits": [{"trait": {"path": "TrafficObserver", "id": 9},
                                              "generic_params": []}],
                                  "lifetime": null}}}], "constraints": []}}}}]],
                          "output": null}}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_erldist", "observer", "TrafficObserver"],
                            "kind": "trait"}},
            "external_crates": {"3": {"name": "erly_erldist"}}
        });
        let mut libs = libs();
        libs.insert("erly_erldist".into(), "erly-erldist".into());
        let gaps = analyse("erly-demo", &doc, &libs).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_erldist::TrafficObserver");
        assert_eq!(gaps[0].site, "fn set_traffic_observer");
    }

    /// A public *type's* own parameters are surface: nobody can write
    /// `FleetSession<'_, A>` down without satisfying `A: Adapter`, and
    /// `erly-cluster-fanout`'s own doctest spells the bound in full
    /// because the crate gives it no local name. A free function's
    /// bounds stay out -- its caller passes a concrete argument.
    #[test]
    fn a_public_types_own_generic_bound_is_counted() {
        let generics = json!({
            "params": [{"name": "A", "kind": {"type": {
                "bounds": [{"trait_bound": {"trait": {"path": "Adapter", "id": 9},
                                            "generic_params": [], "modifier": "none"}}],
                "default": null, "is_synthetic": false}}}],
            "where_predicates": []
        });
        let doc = |on_struct: bool| {
            let (struct_generics, fn_generics) = if on_struct {
                (
                    generics.clone(),
                    json!({"params": [], "where_predicates": []}),
                )
            } else {
                (
                    json!({"params": [], "where_predicates": []}),
                    generics.clone(),
                )
            };
            json!({
                "root": 0,
                "index": {
                    "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                          "inner": {"module": {"is_crate": true, "items": [1, 2],
                                               "is_stripped": false}}},
                    "1": {"id": 1, "crate_id": 0, "name": "FleetSession",
                          "span": {"filename": "src/session.rs", "begin": [49, 0]},
                          "inner": {"struct": {"kind": {"plain": {"fields": [],
                                    "has_stripped_fields": true}},
                                    "generics": struct_generics, "impls": []}}},
                    "2": {"id": 2, "crate_id": 0, "name": "survey", "span": null,
                          "inner": {"function": {
                              "sig": {"inputs": [], "output": null},
                              "generics": fn_generics}}}
                },
                "paths": {"9": {"crate_id": 3,
                                "path": ["erly_erldist", "connection", "Adapter"],
                                "kind": "trait"}},
                "external_crates": {"3": {"name": "erly_erldist"}}
            })
        };
        let mut libs = libs();
        libs.insert("erly_erldist".into(), "erly-erldist".into());

        let gaps = analyse("erly-demo", &doc(true), &libs).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_erldist::Adapter");
        assert_eq!(gaps[0].site, "struct FleetSession generic parameters");

        let gaps = analyse("erly-demo", &doc(false), &libs).unwrap();
        assert!(
            gaps.is_empty(),
            "free-function bounds are not surface: {gaps:?}"
        );
    }

    /// A crate re-exporting `erly_erldist::AsyncAdapter`, and the
    /// defining crate's JSON that carries the trait's actual body.
    ///
    /// `enqueue` returns `Result<(), EnqueueError>` and `poll` returns
    /// `Vec<DistEvent>`; `Waker`'s bound is `AdapterWaker`. None of
    /// those items are in the re-exporting crate's index -- they are
    /// ordinary items in `erly_erldist`'s -- which is the whole reason
    /// the corpus exists.
    fn trait_corpus(reexport_enqueue_error: bool) -> (Value, Corpus) {
        let mut root_items = json!([1]);
        if reexport_enqueue_error {
            root_items = json!([1, 2]);
        }
        let mut index = json!({
            "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                  "inner": {"module": {"is_crate": true, "items": root_items,
                                       "is_stripped": false}}},
            "1": {"id": 1, "crate_id": 0, "name": "AsyncAdapter", "span": null,
                  "inner": {"use": {"source": "erly_erldist::AsyncAdapter",
                                    "name": "AsyncAdapter", "id": 40, "is_glob": false}}}
        });
        if reexport_enqueue_error {
            index.as_object_mut().unwrap().insert(
                "2".into(),
                json!({"id": 2, "crate_id": 0, "name": "EnqueueError", "span": null,
                       "inner": {"use": {"source": "erly_erldist::EnqueueError",
                                         "name": "EnqueueError", "id": 41, "is_glob": false}}}),
            );
        }
        let consumer = json!({
            "root": 0,
            "index": index,
            "paths": {
                "40": {"crate_id": 3, "path": ["erly_erldist", "async_adapter", "AsyncAdapter"],
                       "kind": "trait"},
                "41": {"crate_id": 3, "path": ["erly_erldist", "async_adapter", "EnqueueError"],
                       "kind": "enum"}
            },
            "external_crates": {"3": {"name": "erly_erldist"}}
        });
        let source = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_erldist", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [7],
                                           "is_stripped": false}}},
                "7": {"id": 7, "crate_id": 0, "name": "AsyncAdapter",
                      "span": {"filename": "src/async_adapter.rs", "begin": [95, 0]},
                      "inner": {"trait": {
                          "is_auto": false, "is_unsafe": false, "is_dyn_compatible": false,
                          "items": [8, 9], "implementations": [],
                          "generics": {"params": [], "where_predicates": []},
                          "bounds": []}}},
                "8": {"id": 8, "crate_id": 0, "name": "enqueue",
                      "span": {"filename": "src/async_adapter.rs", "begin": [156, 4]},
                      "inner": {"function": {"sig": {
                          "inputs": [["msg", {"resolved_path": {"path": "DistMessage", "id": 21}}]],
                          "output": {"resolved_path": {"path": "EnqueueError", "id": 22}}}}}},
                "9": {"id": 9, "crate_id": 0, "name": "Waker",
                      "span": {"filename": "src/async_adapter.rs", "begin": [105, 4]},
                      "inner": {"assoc_type": {
                          "type": null,
                          "generics": {"params": [], "where_predicates": []},
                          "bounds": [{"trait_bound": {
                              "trait": {"path": "AdapterWaker", "id": 23},
                              "generic_params": [], "modifier": "none"}}]}}}
            },
            "paths": {
                "7": {"crate_id": 0, "path": ["erly_erldist", "async_adapter", "AsyncAdapter"],
                      "kind": "trait"},
                "21": {"crate_id": 0, "path": ["erly_erldist", "message", "DistMessage"],
                       "kind": "enum"},
                "22": {"crate_id": 0, "path": ["erly_erldist", "async_adapter", "EnqueueError"],
                       "kind": "enum"},
                "23": {"crate_id": 0, "path": ["erly_erldist", "connection", "AdapterWaker"],
                       "kind": "trait"}
            },
            "external_crates": {}
        });
        let mut corpus = Corpus::default();
        corpus
            .docs
            .insert("erly_erldist".into(), CrateDoc::new(source));
        (consumer, corpus)
    }

    fn erldist_libs() -> HashMap<String, String> {
        let mut libs = libs();
        libs.insert("erly_erldist".into(), "erly-erldist".into());
        libs
    }

    /// The blind spot this loader closes. `pub use erly_erldist::AsyncAdapter;`
    /// is an authoring surface -- an implementor has to spell
    /// `EnqueueError`, `DistMessage` and `AdapterWaker` -- and every one
    /// of those items lives in erly-erldist's index, not the
    /// re-exporting crate's, so the per-crate walk never saw them.
    #[test]
    fn a_reexported_foreign_traits_own_surface_is_counted() {
        let (doc, corpus) = trait_corpus(false);
        let gaps = analyse_crate("erly-demo", &doc, &erldist_libs(), &corpus).unwrap();
        let keys: Vec<&str> = gaps.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "erly_erldist::AdapterWaker",
                "erly_erldist::DistMessage",
                "erly_erldist::EnqueueError",
            ],
            "{gaps:?}"
        );
        let enqueue = gaps
            .iter()
            .find(|g| g.key.ends_with("EnqueueError"))
            .unwrap();
        assert_eq!(enqueue.site, "re-exported trait AsyncAdapter fn enqueue");
        assert_eq!(enqueue.loc, "src/async_adapter.rs:156");
        let waker = gaps
            .iter()
            .find(|g| g.key.ends_with("AdapterWaker"))
            .unwrap();
        assert_eq!(
            waker.site,
            "re-exported trait AsyncAdapter associated type Waker"
        );
    }

    /// Re-exporting the type alongside the trait clears its line, on the
    /// same terms as any other gap: the ledger only shrinks, so a fix
    /// has to be visible to the gate.
    #[test]
    fn reexporting_a_traits_vocabulary_clears_that_line() {
        let (doc, corpus) = trait_corpus(true);
        let gaps = analyse_crate("erly-demo", &doc, &erldist_libs(), &corpus).unwrap();
        let keys: Vec<&str> = gaps.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(
            keys,
            ["erly_erldist::AdapterWaker", "erly_erldist::DistMessage"],
            "{gaps:?}"
        );
    }

    /// Without the defining crate in the corpus there is nothing to
    /// walk, and the check must report nothing rather than guess. This
    /// is also what keeps third-party traits out: `tokio::io::AsyncRead`
    /// has no workspace JSON, so re-exporting it obliges nothing.
    #[test]
    fn a_trait_whose_defining_crate_is_absent_is_not_walked() {
        let (doc, _) = trait_corpus(false);
        let gaps = analyse_crate("erly-demo", &doc, &erldist_libs(), &Corpus::default()).unwrap();
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    /// One ledger line cannot carry two verdicts, so two same-named
    /// types from one defining crate have to fail rather than have the
    /// second silently dropped.
    #[test]
    fn two_types_colliding_on_one_ledger_key_are_rejected() {
        let field = |id: u64, name: &str, line: u64, ty: u64| {
            json!({"id": id, "crate_id": 0, "name": name,
                   "span": {"filename": "src/lib.rs", "begin": [line, 4]},
                   "inner": {"struct_field": {"resolved_path": {"id": ty}}}})
        };
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1],
                                           "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "Holder", "span": null,
                      "inner": {"struct": {"kind": {"plain": {"fields": [2, 3],
                                "has_stripped_fields": false}}, "impls": []}}},
                "2": field(2, "one", 10, 8),
                "3": field(3, "two", 11, 9)
            },
            "paths": {
                "8": {"crate_id": 3, "path": ["erly_etf", "a", "Foo"], "kind": "struct"},
                "9": {"crate_id": 3, "path": ["erly_etf", "b", "Foo"], "kind": "struct"}
            },
            "external_crates": {"3": {"name": "erly_etf"}}
        });
        let err = analyse("erly-demo", &doc, &libs()).unwrap_err();
        assert!(err.contains("erly_etf::a::Foo"), "{err}");
        assert!(err.contains("erly_etf::b::Foo"), "{err}");
    }

    /// The false-positive class the regex prototype could not see: an
    /// enum variant that happens to share a foreign type's name is a
    /// variant, not a type reference.
    #[test]
    fn a_variant_named_after_a_type_is_not_a_type_reference() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "MsaccState", "span": null,
                      "inner": {"enum": {"variants": [2], "has_stripped_variants": false}}},
                "2": {"id": 2, "crate_id": 0, "name": "Port", "span": null,
                      "inner": {"variant": {"kind": "unit"}}}
            },
            "paths": {"1": {"crate_id": 0, "path": ["erly_demo", "MsaccState"], "kind": "enum"}},
            "external_crates": {}
        });
        assert!(analyse("erly-demo", &doc, &libs()).unwrap().is_empty());
    }

    /// Third-party crates are out of scope: a consumer taking a
    /// dependency on `tokio` is ordinary, and re-exporting all of tokio
    /// through every `-tokio` client would be public surface for its own
    /// sake.
    #[test]
    fn non_workspace_crates_are_not_flagged() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "Holder", "span": null,
                      "inner": {"struct": {"kind": {"plain": {"fields": [2],
                                "has_stripped_fields": false}}, "impls": []}}},
                "2": {"id": 2, "crate_id": 0, "name": "sock", "span": null,
                      "inner": {"struct_field": {"resolved_path": {"id": 9, "path": "TcpStream"}}}}
            },
            "paths": {"9": {"crate_id": 4, "path": ["tokio", "net", "TcpStream"], "kind": "struct"}},
            "external_crates": {"4": {"name": "tokio"}}
        });
        assert!(analyse("erly-demo", &doc, &libs()).unwrap().is_empty());
    }

    /// Trait-impl methods are reached through the trait, not spelled by
    /// the caller, so their signatures do not create a naming obligation.
    /// `impl From<DistTokioError> for E` is the recurring shape.
    #[test]
    fn trait_impl_method_signatures_are_not_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": {"path": "From", "id": 8},
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "from", "span": null,
                      "inner": {"function": {"sig": {
                          "inputs": [["value", {"resolved_path": {"id": 9}}]],
                          "output": null}}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_etf", "DecodeError"], "kind": "enum"}},
            "external_crates": {"3": {"name": "erly_etf"}}
        });
        assert!(analyse("erly-demo", &doc, &libs()).unwrap().is_empty());
    }

    /// The same signature on an inherent impl *is* counted -- the caller
    /// has to name the argument type to call it. This is the case the
    /// regex pass got backwards for `erly-anchor::Anchor::install`,
    /// clearing it because the method's module is private while the
    /// method itself is reachable through a re-exported type.
    #[test]
    fn inherent_method_signatures_are_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": null,
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "install", "span":
                      {"filename": "src/anchor.rs", "begin": [121, 4]},
                      "inner": {"function": {"sig": {
                          "inputs": [["local_node", {"resolved_path": {"id": 9}}]],
                          "output": null}}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_symbols", "node_name", "NodeName"],
                            "kind": "struct"}},
            "external_crates": {"3": {"name": "erly_symbols"}}
        });
        let gaps = analyse("erly-demo", &doc, &libs()).unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].key, "erly_symbols::NodeName");
        assert_eq!(gaps[0].site, "fn install");
    }

    #[test]
    fn baseline_entry_without_a_reason_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(&path, "# comment\nerly-demo\terly_etf::Term\n").unwrap();
        let err = load_baseline(&path).unwrap_err();
        assert!(err.contains("has no reason"), "{err}");
    }

    /// Reasons are free text, and `#` is punctuation in free text.
    /// Stripping from the first `#` anywhere on the line silently
    /// truncated any reason that used one.
    #[test]
    fn a_hash_inside_a_reason_is_not_treated_as_a_comment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(
            &path,
            "# real comment\nerly-demo\terly_etf::Term\tsee erly-etf issue #12 for the shape\n",
        )
        .unwrap();
        let baseline = load_baseline(&path).unwrap();
        assert_eq!(
            baseline[&("erly-demo".to_string(), "erly_etf::Term".to_string())],
            "see erly-etf issue #12 for the shape"
        );
    }

    #[test]
    fn baseline_round_trips_crate_key_and_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(
            &path,
            "\n# ledger\nerly-demo\terly_etf::Term\ttodo: pre-dates the gate\n",
        )
        .unwrap();
        let baseline = load_baseline(&path).unwrap();
        assert_eq!(
            baseline[&("erly-demo".to_string(), "erly_etf::Term".to_string())],
            "todo: pre-dates the gate"
        );
    }

    fn gap(crate_name: &str, key: &str) -> Gap {
        Gap {
            crate_name: crate_name.into(),
            key: key.into(),
            full_path: key.into(),
            site: "fn demo".into(),
            loc: "src/lib.rs:1".into(),
        }
    }

    #[test]
    fn an_unlisted_gap_fails_the_gate() {
        let err = report(
            &[gap("erly-demo", "erly_etf::Term")],
            &BTreeMap::new(),
            Path::new("baseline.txt"),
            None,
        )
        .unwrap_err();
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    /// The ratchet: once a gap is fixed its ledger line has to go, or the
    /// gate fails. Without this the baseline would silently re-authorise
    /// a regression.
    #[test]
    fn a_stale_baseline_entry_fails_the_gate() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "todo".to_string(),
        )]);
        let err = report(&[], &baseline, Path::new("baseline.txt"), None).unwrap_err();
        assert!(err.contains("no longer describes a real gap"), "{err}");
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    #[test]
    fn a_listed_gap_passes() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "todo".to_string(),
        )]);
        report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            None,
        )
        .unwrap();
    }

    /// The laundering path: `--write-baseline` marks a fresh gap
    /// `todo:unreviewed`, and without this the very next `check` would
    /// pass, leaving diff review as the only thing standing between a
    /// regenerated ledger and a silent exemption.
    #[test]
    fn an_unreviewed_baseline_entry_fails_the_gate() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            UNREVIEWED.to_string(),
        )]);
        let err = report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            None,
        )
        .unwrap_err();
        assert!(err.contains(UNREVIEWED), "{err}");
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    /// The marker was matched by exact string while reasons are
    /// whitespace-normalised on the way in, so one hand-typed space --
    /// `todo: unreviewed` -- walked straight past the check that exists
    /// to stop exactly that.
    #[test]
    fn an_unreviewed_marker_with_stray_whitespace_still_fails() {
        for spelling in ["todo: unreviewed", "TODO:UNREVIEWED", "todo : un-reviewed"] {
            let baseline = BTreeMap::from([(
                ("erly-demo".to_string(), "erly_etf::Term".to_string()),
                spelling.to_string(),
            )]);
            let err = report(
                &[gap("erly-demo", "erly_etf::Term")],
                &baseline,
                Path::new("baseline.txt"),
                None,
            )
            .unwrap_err();
            assert!(err.contains(UNREVIEWED), "`{spelling}` passed: {err}");
        }
    }

    /// A reason that merely *mentions* the marker is free text and
    /// belongs to review, not to the gate. Normalising must not widen
    /// into substring matching.
    #[test]
    fn a_reason_that_only_mentions_a_marker_is_not_the_marker() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "was todo:unreviewed, now a deliberate exemption: sealed trait".to_string(),
        )]);
        report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            None,
        )
        .unwrap();
    }

    fn reference(revision: &str, keys: &[(&str, &str)]) -> PreDatesReference {
        PreDatesReference {
            revision: revision.into(),
            keys: keys
                .iter()
                .map(|(c, k)| ((*c).to_string(), (*k).to_string()))
                .collect(),
        }
    }

    /// `todo:pre-dates-the-gate` is a claim about the integration
    /// branch, and the integration branch's own ledger settles it. No
    /// rustdoc, no judgement: this is the arithmetic that would have
    /// caught the six lines the first generation of the file got wrong.
    #[test]
    fn a_false_pre_dates_claim_fails_the_gate() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            PRE_DATES.to_string(),
        )]);
        let err = report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            Some(&reference("origin/main", &[])),
        )
        .unwrap_err();
        assert!(err.contains(PRE_DATES), "{err}");
        assert!(err.contains("origin/main"), "{err}");
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    #[test]
    fn a_true_pre_dates_claim_passes() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            PRE_DATES.to_string(),
        )]);
        report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            Some(&reference(
                "origin/main",
                &[("erly-demo", "erly_etf::Term")],
            )),
        )
        .unwrap();
    }

    /// Same hole as the `todo:unreviewed` one: the claim has to be the
    /// claim however it is spelled, or the check is one keystroke of
    /// paraphrase away from inert.
    #[test]
    fn a_respelled_pre_dates_claim_is_still_checked() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "todo: pre dates the gate".to_string(),
        )]);
        let err = report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            Some(&reference("main", &[])),
        )
        .unwrap_err();
        assert!(err.contains(PRE_DATES), "{err}");
    }

    /// Every other reason is free text a human has to read; the gate has
    /// nothing to say about it and must not invent a verdict.
    #[test]
    fn a_non_pre_dates_reason_is_not_measured_against_the_reference() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "deliberate: the `pub type` alias binds this name already".to_string(),
        )]);
        report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
            Some(&reference("origin/main", &[])),
        )
        .unwrap();
    }

    /// One gap cannot carry two verdicts. `analyse_crate` already fails
    /// loud when two types collapse onto one ledger key; the ledger's own
    /// parser was the remaining place that quietly kept the last writer.
    #[test]
    fn a_duplicate_ledger_key_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(
            &path,
            "erly-demo\terly_etf::Term\ttodo:pre-dates-the-gate\n\
             erly-demo\terly_etf::Term\tdeliberate: sealed\n",
        )
        .unwrap();
        let err = load_baseline(&path).unwrap_err();
        assert!(err.contains("duplicate ledger entry"), "{err}");
        assert!(err.contains("todo:pre-dates-the-gate"), "{err}");
    }

    /// rustdoc splits consts across `constant` (free) and `assoc_const`
    /// (in an `impl` or a `trait`). Reading only the first missed
    /// `erly-cluster`'s
    /// `impl ProcessInfoKeys { pub const DEFAULT: &'static [Item]; }`.
    #[test]
    fn an_associated_const_is_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": null,
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "DEFAULT",
                      "span": {"filename": "src/process.rs", "begin": [98, 4]},
                      "inner": {"assoc_const": {
                          "type": {"slice": {"resolved_path": {"path": "Item", "id": 9}}},
                          "value": null}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_process_info", "keys", "Item"],
                            "kind": "enum"}},
            "external_crates": {"3": {"name": "erly_process_info"}}
        });
        let mut libs = libs();
        libs.insert("erly_process_info".into(), "erly-process-info".into());
        let gaps = analyse("erly-demo", &doc, &libs).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_process_info::Item");
        assert_eq!(gaps[0].site, "const DEFAULT");
    }

    /// An associated type's *bounds* are an obligation on the
    /// implementor, exactly as a struct's parameter bounds are on the
    /// user. Only the default (`assoc_type.type`) was read.
    #[test]
    fn an_associated_types_bound_is_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "Substrate",
                      "span": {"filename": "src/subject.rs", "begin": [31, 4]},
                      "inner": {"assoc_type": {
                          "type": null,
                          "generics": {"params": [], "where_predicates": []},
                          "bounds": [{"trait_bound": {
                              "trait": {"path": "NodeSubstrate", "id": 9},
                              "generic_params": [], "modifier": "none"}}]}}}
            },
            "paths": {"9": {"crate_id": 3,
                            "path": ["erly_node_substrate", "substrate", "NodeSubstrate"],
                            "kind": "trait"}},
            "external_crates": {"3": {"name": "erly_node_substrate"}}
        });
        let mut libs = libs();
        libs.insert("erly_node_substrate".into(), "erly-node-substrate".into());
        let gaps = analyse("erly-demo", &doc, &libs).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_node_substrate::NodeSubstrate");
        assert_eq!(gaps[0].site, "associated type Substrate");
    }

    /// Supertraits live in `trait.bounds`, a sibling of
    /// `trait.generics`, so scanning the parameter list never saw them.
    /// Nobody can write `impl Foo for X` without naming `Adapter`.
    #[test]
    fn a_supertrait_is_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "Foo",
                      "span": {"filename": "src/lib.rs", "begin": [12, 0]},
                      "inner": {"trait": {
                          "is_auto": false, "is_unsafe": false, "is_dyn_compatible": true,
                          "items": [], "implementations": [],
                          "generics": {"params": [], "where_predicates": []},
                          "bounds": [{"trait_bound": {
                              "trait": {"path": "Adapter", "id": 9},
                              "generic_params": [], "modifier": "none"}}]}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_erldist", "connection", "Adapter"],
                            "kind": "trait"}},
            "external_crates": {"3": {"name": "erly_erldist"}}
        });
        let mut libs = libs();
        libs.insert("erly_erldist".into(), "erly-erldist".into());
        let gaps = analyse("erly-demo", &doc, &libs).unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].key, "erly_erldist::Adapter");
        assert_eq!(gaps[0].site, "trait Foo supertraits");
    }
}
