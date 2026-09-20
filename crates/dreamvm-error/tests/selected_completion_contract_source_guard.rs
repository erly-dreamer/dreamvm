//! Exact structural guard for the selected completion and yielding-root law.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn source(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn lexical_section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing section start: {start}"))
        .1
        .split_once(end)
        .unwrap_or_else(|| panic!("missing section end: {end}"))
        .0
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("dreamvm-error remains below the workspace crates directory")
        .parent()
        .expect("workspace crates directory remains below the workspace root")
        .to_owned()
}

fn count_rust_occurrences(root: &Path, needle: &str) -> BTreeMap<String, usize> {
    fn visit(
        workspace: &Path,
        directory: &Path,
        needle: &str,
        counts: &mut BTreeMap<String, usize>,
    ) {
        for entry in fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", directory.display()))
        {
            let entry = entry.expect("Rust source directory entry");
            let path = entry.path();
            if path.is_dir() {
                visit(workspace, &path, needle, counts);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let contents = source(&path);
                let count = contents.matches(needle).count();
                if count != 0 {
                    let relative = path
                        .strip_prefix(workspace)
                        .expect("source remains below workspace")
                        .to_string_lossy()
                        .replace('\\', "/");
                    assert!(
                        counts.insert(relative.clone(), count).is_none(),
                        "duplicate source path in exception census: {relative}"
                    );
                }
            }
        }
    }

    let mut counts = BTreeMap::new();
    let crates = root.join("crates");
    for entry in fs::read_dir(&crates)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", crates.display()))
    {
        let source_root = entry.expect("workspace crate entry").path().join("src");
        if source_root.is_dir() {
            visit(root, &source_root, needle, &mut counts);
        }
    }
    counts
}

#[test]
fn selected_exception_transfer_has_no_legacy_off_heap_authority() {
    let root = workspace_root();
    let actual = count_rust_occurrences(&root, "OffHeapException");
    let expected = BTreeMap::from([
        (
            "crates/dreamvm-bif-erlang/src/dirty_rustler_vm.rs".to_owned(),
            2,
        ),
        ("crates/dreamvm-bif-inet/src/tcp.rs".to_owned(), 1),
        ("crates/dreamvm-bif-macro/src/lib.rs".to_owned(), 2),
        ("crates/dreamvm-bif-ssl/src/tls.rs".to_owned(), 1),
        ("crates/dreamvm-error/src/exception.rs".to_owned(), 4),
        ("crates/dreamvm-error/src/lib.rs".to_owned(), 3),
        ("crates/dreamvm-interp/src/code_service.rs".to_owned(), 4),
        ("crates/dreamvm-rustler-shim/src/lib.rs".to_owned(), 1),
        ("crates/dreamvm-sched/src/code_service.rs".to_owned(), 4),
    ]);
    assert_eq!(
        actual, expected,
        "every legacy exception-transfer occurrence must remain explicitly accounted"
    );

    let exception = source(root.join("crates/dreamvm-error/src/exception.rs"));
    for item in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n#[derive(Debug, Clone, PartialEq)]\npub struct OffHeapException",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nimpl OffHeapException",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nconst _: () = {\n    const fn assert_send_sync<T: Send + Sync>() {}\n    assert_send_sync::<OffHeapException>();",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    #[test]\n    fn off_heap_round_trip_preserves_every_exception_field()",
    ] {
        assert!(
            exception.contains(item),
            "legacy exception item lost its direct cfg: {item}"
        );
    }

    let facade = source(root.join("crates/dreamvm-error/src/lib.rs"));
    assert!(facade.contains(
        "pub use exception::Exception;\n#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub use exception::OffHeapException;"
    ));
    let rustler = source(root.join("crates/dreamvm-rustler-shim/src/lib.rs"));
    assert!(rustler.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        pub use dreamvm_error::OffHeapException;"
    ));

    let interp = source(root.join("crates/dreamvm-interp/src/code_service.rs"));
    for legacy in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nuse dreamvm_error::{Exception, OffHeapException};",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\ntype LoadBinaryPurgeCompletion = Result<OffHeapTerm, OffHeapException>;",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn load_binary_trap_completion",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn complete(&self, outcome: Result<OffHeapTerm, OffHeapException>",
    ] {
        assert!(
            interp.contains(legacy),
            "interpreter legacy transfer lost its cfg: {legacy}"
        );
    }
    assert!(interp.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\ntype LoadBinaryPurgeCompletion = TrapCompletion;"
    ));
    let scheduler = source(root.join("crates/dreamvm-sched/src/code_service.rs"));
    for legacy in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nuse dreamvm_error::{Exception, OffHeapException};",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub(crate) struct CodeServiceReply",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn code_reply",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n                    {\n                        reply\n                            .outcome",
    ] {
        assert!(
            scheduler.contains(legacy),
            "scheduler legacy transfer lost its cfg: {legacy}"
        );
    }
    let selected_reply = lexical_section(
        &scheduler,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) struct CodeServiceReply",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn code_reply",
    );
    assert!(selected_reply.contains("completion: TrapCompletion"));
    assert!(!selected_reply.contains("OffHeapException"));

    let provider = source(root.join("crates/dreamvm-bif-erlang/src/dirty_rustler_vm.rs"));
    assert!(provider.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nuse dreamvm_error::{Exception, NativeOutcome, OffHeapException};"
    ));
    assert!(
        provider
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub fn run_admitted")
    );
    let macro_source = source(root.join("crates/dreamvm-bif-macro/src/lib.rs"));
    let legacy = macro_source
        .find("::__dreamvm_legacy_stateless_bif! {\n                #legacy")
        .expect("dirty legacy shim stays inside its selector");
    let rejection = macro_source[legacy..]
        .find("selected stateless dispatch rejects dirty BIF registrations")
        .map(|offset| legacy + offset)
        .expect("selected dirty declaration stays rejected");
    assert!(legacy < rejection);

    let inet = source(root.join("crates/dreamvm-bif-inet/src/tcp.rs"));
    assert!(inet.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    #[test]\n    fn bif_without_runtime_returns_no_runtime_error()"
    ));
    let ssl = source(root.join("crates/dreamvm-bif-ssl/src/tls.rs"));
    assert!(
        ssl.contains(
            "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]\nmod tests {"
        )
    );
}

#[test]
fn selected_trap_completion_has_one_resume_arm() {
    let error = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
    let completion = lexical_section(
        &error,
        "pub enum TrapCompletion {",
        "/// Single-use destination-scoped continuation for one native completion.",
    );

    let variants: Vec<_> = completion
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != "}" && !line.starts_with("///"))
        .collect();
    assert_eq!(variants, ["Resume(Box<dyn ResumeRecipe + Send>),"]);
    for forbidden in [
        "Owned(Result<OwnedTerm, OwnedException>)",
        "Owned(OwnedTerm)",
        "Raised(OwnedException)",
    ] {
        assert!(
            !completion.contains(forbidden),
            "TrapCompletion recovered a second owned terminal: {forbidden}"
        );
    }

    assert!(error.contains("std::future::Future<Output = TrapCompletion> + Send + 'static"));
}

#[test]
fn selected_deferred_message_completion_excludes_the_legacy_term_step() {
    let error = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
    assert!(error.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n#[doc(hidden)]\npub enum DeferredMessageBuildStep"
    ));
}

#[test]
fn selected_destination_build_adapters_share_one_consuming_recipe() {
    let resume = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resume.rs"));

    for required in [
        "struct DestinationBuildRecipe<Build>(Build);",
        "context.return_term(|builder, roots|",
        "pub fn return_build<Build>",
        "pub fn return_tuple<const N: usize, Build>",
        "pub fn return_list<T, Build>",
        "return_build(move |builder|",
        "values.into_iter().rev()",
    ] {
        assert!(
            resume.contains(required),
            "missing destination-build adapter law: {required}"
        );
    }
    for forbidden in [
        "TermBuildRootCohort",
        "Vec<BuiltTerm",
        "Box<BuiltTerm",
        "macro_rules!",
        "TrapCompletion::",
    ] {
        assert!(
            !resume.contains(forbidden),
            "destination-build adapters expose a forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_owned_payloads_use_standard_consuming_recipes() {
    let resume = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resume.rs"));

    for required in [
        "enum OwnedCompletionRecipe {",
        "Return(OwnedTerm),",
        "Raise(OwnedException),",
        "Self::Return(value) => context.return_owned_term(value)",
        "Self::Raise(exception) => context.raise_owned_exception(exception)",
        "pub fn return_owned(value: OwnedTerm) -> Box<dyn ResumeRecipe + Send>",
        "pub fn raise_owned(exception: OwnedException) -> Box<dyn ResumeRecipe + Send>",
    ] {
        assert!(
            resume.contains(required),
            "missing owned completion recipe law: {required}"
        );
    }
    assert!(
        !resume.contains("TrapCompletion::"),
        "owned payload adapters must not restore a second completion arm"
    );
}

#[test]
fn selected_owned_role_raise_is_one_context_latched_destination_terminal() {
    let error = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
    let destination = lexical_section(
        &error,
        "pub trait ResumeDestination {",
        "/// Nonescaping scheduler authority for one native-completion transaction.",
    );
    let context = lexical_section(
        &error,
        "pub fn raise_owned_terms_build(",
        "/// Install one owned exception and finish this resume transaction.",
    );

    for required in [
        "fn install_raise_owned_terms_build(",
        "values: Vec<dreamvm_term::OwnedTerm>",
        "plan: dreamvm_term::PreparedTermBuildPlan",
    ] {
        assert!(destination.contains(required));
    }
    assert_eq!(context.matches("self.begin_attempt()?").count(), 1);
    assert_eq!(
        context
            .matches(".install_raise_owned_terms_build(class, values, plan)?")
            .count(),
        1
    );
    assert_eq!(
        context
            .matches("self.terminal = ResumeContextTerminal::Raised")
            .count(),
        1
    );
    for forbidden in ["Term::", "OffHeapTerm", "from_raw", "into_raw", "clone()"] {
        assert!(
            !context.contains(forbidden),
            "owned-role raise restored forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_yielding_continuations_retain_only_root_identifiers() {
    let error = source(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
    let root_id = lexical_section(
        &error,
        "pub struct YieldingRootId {",
        "/// Opaque identity of one process-resident immutable map snapshot.",
    );
    for field in ["wrapper_generation:", "slot_index:", "slot_generation:"] {
        assert!(
            root_id.contains(field),
            "missing yielding-root field: {field}"
        );
    }
    assert!(!root_id.contains("ExecutionWord"));
    assert!(!root_id.contains("OwnedTerm"));

    let continuation = lexical_section(
        &error,
        "pub trait YieldingBifContinuation: 'static {",
        "/// One bounded slice of a mailbox message whose payload is built directly",
    );
    assert!(continuation.contains("context: &mut YieldingResumeContext<'_>"));
    assert!(!continuation.contains("fn execution_word_roots_mut"));
}

#[test]
fn interpreter_slab_owns_and_enumerates_selected_yielding_words() {
    let root = workspace_root();
    let interp = source(root.join("crates/dreamvm-interp/src/lib.rs"));
    let slab = lexical_section(
        &interp,
        "struct ResidentYieldingRootSlot {",
        "struct ResidentYieldingMapSnapshotSlot {",
    );

    for required in [
        "value: Option<ProcessWord>",
        "struct ResidentYieldingRootSlab {",
        "slots: Vec<ResidentYieldingRootSlot>",
        "occupied: usize",
        "fn root_count(&self) -> usize",
        "fn visit_roots_mut<'roots>",
        "if let Some(value) = slot.value.as_mut()",
    ] {
        assert!(
            slab.contains(required),
            "missing yielding-slab law: {required}"
        );
    }

    let inventory = lexical_section(
        &interp,
        "pub fn visit_execution_roots_mut<'roots>(",
        "/// Declare exact execution-root counts without invoking a mutable visitor.",
    );
    assert!(inventory.contains("continuation.visit_roots_mut("));
    assert!(inventory.contains("|slot| visit(InterpreterExecutionRootRole::YieldingBif, slot)"));
    assert!(inventory.contains("InterpreterExecutionRootRole::YieldingBif"));
}

#[test]
fn governing_docs_do_not_restore_retired_completion_or_yielding_visitor_contracts() {
    let root = workspace_root();
    for relative in [
        "docs/decisions/0041-separate-execution-words-from-term-ownership.md",
        "docs/design/term/term-heap-kernel-migration.md",
        "docs/design/term/execution-word-holder-inventory.md",
        "docs/design/term/slice-5b-production-cutover-inventory.md",
    ] {
        let document = source(root.join(relative));
        assert!(
            !document.contains("TrapCompletion::Owned"),
            "{relative} restored the retired owned completion arm"
        );
        assert!(
            !document.contains("Owned(Result<OwnedTerm, OwnedException>)"),
            "{relative} restored the retired owned completion arm"
        );
    }

    let decision =
        source(root.join("docs/decisions/0041-separate-execution-words-from-term-ownership.md"));
    let design = source(root.join("docs/design/term/term-heap-kernel-migration.md"));
    for document in [&decision, &design] {
        assert!(document.contains("YieldingRootId"));
        assert!(document.contains("interpreter-owned generational"));
        assert!(document.contains("continuation has no selected word visitor"));
    }
}
