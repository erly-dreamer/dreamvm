//! Source boundary for callable-generation admission and purge authority.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn read(workspace: &Path, relative: &str) -> String {
    fs::read_to_string(workspace.join(relative)).expect("guarded Rust source")
}

fn strip_cfg_test_item(source: &str, signature: &str) -> String {
    let Some(signature_start) = source.find(signature) else {
        return source.to_owned();
    };
    let attribute_start = source[..signature_start]
        .rfind("#[cfg(test)]")
        .expect("test-only authority helper attribute");
    let open = source[signature_start..]
        .find('{')
        .map(|offset| signature_start + offset)
        .expect("test-only authority helper body");
    let mut depth = 0usize;
    let mut close = None;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + offset + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close.expect("balanced test-only authority helper");
    format!("{}{}", &source[..attribute_start], &source[close..])
}

fn next_cfg_test_module(source: &str) -> Option<(usize, usize)> {
    ["#[cfg(test)]", "#[cfg(all(test,"]
        .into_iter()
        .flat_map(|marker| source.match_indices(marker).map(|(start, _)| start))
        .filter_map(|attribute_start| {
            let attribute_end = source[attribute_start..]
                .find(")]")
                .map(|offset| attribute_start + offset + 2)?;
            let module_start = attribute_end
                + source[attribute_end..].find(|character: char| !character.is_whitespace())?;
            source[module_start..]
                .starts_with("mod ")
                .then_some((attribute_start, module_start))
        })
        .min_by_key(|(attribute_start, _)| *attribute_start)
}

fn matching_rust_brace(source: &str, open: usize) -> usize {
    let bytes = source.as_bytes();
    let mut index = open;
    let mut depth = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                let mut comment_depth = 1usize;
                while index < bytes.len() && comment_depth != 0 {
                    if bytes[index..].starts_with(b"/*") {
                        comment_depth += 1;
                        index += 2;
                    } else if bytes[index..].starts_with(b"*/") {
                        comment_depth -= 1;
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
            }
            b'"' => {
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index = (index + 2).min(bytes.len()),
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            }
            b'\'' => {
                let line_end = bytes[index + 1..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(bytes.len(), |offset| index + 1 + offset);
                if let Some(close) = bytes[index + 1..line_end]
                    .iter()
                    .position(|byte| *byte == b'\'')
                    .map(|offset| index + 1 + offset)
                    .filter(|close| *close - index <= 8)
                {
                    index = close + 1;
                } else {
                    index += 1;
                }
            }
            b'r' | b'b' => {
                let raw_start = if bytes[index] == b'b' && bytes.get(index + 1) == Some(&b'r') {
                    index + 1
                } else {
                    index
                };
                let mut cursor = raw_start + 1;
                while bytes.get(cursor) == Some(&b'#') {
                    cursor += 1;
                }
                if bytes.get(cursor) != Some(&b'"') {
                    index += 1;
                    continue;
                }
                let hashes = cursor - raw_start - 1;
                index = cursor + 1;
                while index < bytes.len() {
                    if bytes[index] == b'"'
                        && bytes
                            .get(index + 1..index + 1 + hashes)
                            .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
                    {
                        index += 1 + hashes;
                        break;
                    }
                    index += 1;
                }
            }
            b'{' => {
                depth += 1;
                index += 1;
            }
            b'}' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    panic!("balanced inline test module")
}

fn rust_item<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("guarded Rust item");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded Rust item body");
    let close = matching_rust_brace(source, open);
    &source[start..close]
}

fn cfg_block<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source.find(marker).expect("guarded cfg branch");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded cfg branch body");
    let close = matching_rust_brace(source, open);
    &source[start..close]
}

fn assert_ordered(source: &str, markers: &[&str], contract: &str) {
    let mut cursor = 0usize;
    for marker in markers {
        let offset = source[cursor..]
            .find(marker)
            .unwrap_or_else(|| panic!("{contract}: missing `{marker}`"));
        cursor += offset + marker.len();
    }
}

fn strip_cfg_test_modules(mut source: String) -> String {
    while let Some((attribute_start, module_start)) = next_cfg_test_module(&source) {
        let semicolon = source[module_start..]
            .find(';')
            .map(|offset| module_start + offset);
        let open = source[module_start..]
            .find('{')
            .map(|offset| module_start + offset);
        if semicolon.is_some_and(|semicolon| open.is_none_or(|open| semicolon < open)) {
            source.replace_range(
                attribute_start..=semicolon.expect("test module semicolon"),
                "",
            );
            continue;
        }
        let open = open.expect("inline test module body");
        let close = matching_rust_brace(&source, open);
        source.replace_range(attribute_start..close, "");
    }
    source
}

fn declaration_attributes<'a>(source: &'a str, declaration: &str) -> &'a str {
    let declaration_start = source.find(declaration).expect("authority declaration");
    let attributes_start = source[..declaration_start]
        .rfind("#[doc(hidden)]")
        .expect("hidden authority attribute");
    &source[attributes_start..declaration_start]
}

fn declaration_prefix<'a>(source: &'a str, declaration: &str) -> &'a str {
    let declaration_start = source.find(declaration).expect("authority declaration");
    let prefix_start = source[..declaration_start]
        .rfind("\n\n")
        .map_or(0, |start| start + 2);
    &source[prefix_start..declaration_start]
}

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("workspace source directory") {
        let path = entry.expect("workspace source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && path
                .components()
                .any(|component| component.as_os_str() == "src")
        {
            output.push(path);
        }
    }
}

fn production_census(workspace: &Path, needle: &str) -> BTreeMap<String, usize> {
    let mut paths = Vec::new();
    rust_sources(&workspace.join("crates"), &mut paths);
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let relative = path
                .strip_prefix(workspace)
                .expect("workspace-relative Rust source")
                .to_string_lossy()
                .into_owned();
            if relative == "crates/dreamvm-code-server/src/registry_activation_claim_tests.rs" {
                return None;
            }
            let source = fs::read_to_string(&path).expect("workspace Rust source");
            let mut production = strip_cfg_test_modules(source);
            if relative == "crates/dreamvm-code-server/src/registry.rs" {
                production = strip_cfg_test_item(
                    &production,
                    "pub(crate) fn complete_old_callable_purge_for_test",
                );
            }
            let count = production.matches(needle).count();
            (count != 0).then_some((relative, count))
        })
        .collect()
}

fn expected(entries: &[(&str, usize)]) -> BTreeMap<String, usize> {
    entries
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect()
}

fn impl_body<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .and_then(|(_, suffix)| suffix.split_once(end))
        .map(|(body, _)| body)
        .expect("bounded authority impl")
}

#[test]
fn callable_generation_authority_and_holder_census_is_exact() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let registry = read(workspace, "crates/dreamvm-code-server/src/registry.rs");
    let registry_storage = strip_cfg_test_modules(registry);
    let registry = registry_storage.as_str();
    let interp = read(workspace, "crates/dreamvm-interp/src/lib.rs");
    let interp_storage = strip_cfg_test_modules(interp);
    let interp = interp_storage.as_str();
    let interp_code_service_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-interp/src/code_service.rs"));
    let interp_code_service = interp_code_service_storage.as_str();
    let process_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-process/src/process.rs"));
    let process = process_storage.as_str();
    let sched_code_service_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/code_service.rs"));
    let sched_code_service = sched_code_service_storage.as_str();
    let beam_storage = strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/beam.rs"));
    let beam = beam_storage.as_str();
    let break_info_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/break_info.rs"));
    let break_info = break_info_storage.as_str();
    let crashdump_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/crashdump.rs"));
    let crashdump = crashdump_storage.as_str();
    let run_loop_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/run_loop/mod.rs"));
    let run_loop = run_loop_storage.as_str();
    let module_load_storage = strip_cfg_test_modules(read(
        workspace,
        "crates/dreamvm-sched/src/run_loop/module_load.rs",
    ));
    let module_load = module_load_storage.as_str();
    let fiber_storage =
        strip_cfg_test_modules(read(workspace, "crates/dreamvm-sched/src/fiber.rs"));
    let fiber = fiber_storage.as_str();
    let drain_storage = strip_cfg_test_modules(read(
        workspace,
        "crates/dreamvm-sched/src/run_loop/drain.rs",
    ));
    let drain = drain_storage.as_str();

    assert!(registry.contains("struct CallableGenerationRecord {"));
    assert!(!registry.contains("pub struct CallableGenerationRecord {"));
    assert!(registry.contains("struct CallableGenerationIdentity {"));
    assert!(!registry.contains("pub struct CallableGenerationIdentity {"));
    assert!(registry.contains(
        "pub struct CallableGenerationLease {\n    record: Arc<CallableGenerationRecord>,\n}"
    ));
    assert!(registry.contains(
        "pub struct CallableGenerationRetry {\n    resolution: tokio::sync::watch::Receiver<Option<CallablePurgeResolution>>,\n    control: Arc<CallablePurgeControl>,\n}"
    ));
    assert!(registry.contains(
        "pub struct CallablePurgeToken {\n    module: Atom,\n    code_server: NonZeroU64,\n    generation: NonZeroU64,\n    attempt: NonZeroU64,\n    control: Arc<CallablePurgeControl>,\n}"
    ));
    assert!(registry.contains(
        "pub struct OldCodeScanIdentity {\n    identity: CallableGenerationIdentity,\n    module: Arc<ActivatedExecutionModule>,\n}"
    ));
    assert!(registry.contains(
        "pub struct PendingOnLoadExecutionLease {\n    record: Arc<CallableGenerationRecord>,\n    entry_ip: usize,\n    code_server_id: u64,\n    generation: NonZeroU64,\n}"
    ));
    assert_eq!(
        declaration_attributes(registry, "pub struct CallableGenerationLease"),
        "#[doc(hidden)]\n#[must_use = \"an admitted activation must retain its callable-generation lease\"]\n"
    );
    assert_eq!(
        declaration_attributes(registry, "pub struct CallablePurgeToken"),
        "#[doc(hidden)]\n#[derive(Debug)]\n"
    );
    assert_eq!(
        declaration_attributes(registry, "pub struct CallableGenerationRetry"),
        "#[doc(hidden)]\n#[derive(Debug)]\n"
    );
    assert_eq!(
        declaration_attributes(registry, "pub struct OldCodeScanIdentity"),
        "#[doc(hidden)]\n"
    );
    for declaration in [
        "pub struct CallableGenerationLease",
        "pub struct CallableGenerationRetry",
        "pub struct CallablePurgeToken",
        "pub struct OldCodeScanIdentity",
    ] {
        let prefix = declaration_prefix(registry, declaration);
        assert!(!prefix.contains("Clone"), "{declaration} gained Clone");
        assert!(!prefix.contains("Copy"), "{declaration} gained Copy");
    }
    for move_only in [
        "CallableGenerationLease",
        "PendingOnLoadExecutionLease",
        "CallableGenerationRetry",
        "CallablePurgeToken",
        "OldCodeScanIdentity",
    ] {
        assert!(
            !registry.contains(&format!("impl Clone for {move_only}")),
            "{move_only} must remain move-only"
        );
        assert!(
            !registry.contains(&format!("impl Copy for {move_only}")),
            "{move_only} must remain move-only"
        );
        for conversion in ["Deref", "AsRef", "Borrow", "Into", "From"] {
            assert!(
                !registry.contains(&format!("impl {conversion} for {move_only}")),
                "{move_only} must not gain {conversion}"
            );
        }
    }
    assert!(!registry.contains("#[derive(Clone)]\npub struct CallableGenerationLease"));
    assert!(!registry.contains("#[derive(Clone, Copy)]\npub struct CallableGenerationLease"));
    assert!(!registry.contains("#[derive(Clone)]\npub struct PendingOnLoadExecutionLease"));
    assert!(!registry.contains("#[derive(Clone, Copy)]\npub struct PendingOnLoadExecutionLease"));
    assert!(!registry.contains("#[derive(Clone)]\npub struct CallableGenerationRetry"));
    assert!(!registry.contains("#[derive(Clone, Copy)]\npub struct CallableGenerationRetry"));
    assert!(!registry.contains("#[derive(Clone)]\npub struct CallablePurgeToken"));
    assert!(!registry.contains("#[derive(Clone, Copy)]\npub struct CallablePurgeToken"));
    assert!(!registry.contains("#[derive(Clone)]\npub struct OldCodeScanIdentity"));
    assert!(!registry.contains("#[derive(Clone, Copy)]\npub struct OldCodeScanIdentity"));
    let lease_impl = impl_body(
        registry,
        "impl CallableGenerationLease {",
        "impl std::fmt::Debug for CallableGenerationLease",
    );
    assert_eq!(lease_impl.matches("pub fn ").count(), 1);
    assert_eq!(lease_impl.matches("pub fn module(").count(), 1);
    assert!(lease_impl.contains("pub fn module(&self) -> &ActivatedExecutionModule"));
    let pending_on_load_impl = impl_body(
        registry,
        "impl PendingOnLoadExecutionLease {",
        "impl std::fmt::Debug for PendingOnLoadExecutionLease",
    );
    assert_eq!(pending_on_load_impl.matches("pub fn ").count(), 2);
    assert_eq!(pending_on_load_impl.matches("pub fn module(").count(), 1);
    assert_eq!(pending_on_load_impl.matches("pub fn entry_ip(").count(), 1);
    assert!(pending_on_load_impl.contains("pub fn module(&self) -> &ActivatedExecutionModule"));
    let scan_impl = impl_body(
        registry,
        "impl OldCodeScanIdentity {",
        "impl std::fmt::Debug for OldCodeScanIdentity",
    );
    assert_eq!(scan_impl.matches("pub fn ").count(), 3);
    assert_eq!(
        scan_impl.matches("pub fn matches_direct_module(").count(),
        1
    );
    assert_eq!(
        scan_impl.matches("pub fn matches_callable_lease(").count(),
        1
    );
    assert_eq!(
        scan_impl
            .matches("pub fn matches_pending_on_load_lease(")
            .count(),
        1
    );
    assert!(scan_impl.contains(
        "pub fn matches_direct_module(&self, module: &ActivatedExecutionModule) -> bool"
    ));
    assert!(
        scan_impl.contains(
            "pub fn matches_callable_lease(&self, lease: &CallableGenerationLease) -> bool"
        )
    );
    assert!(scan_impl.contains(
        "pub fn matches_pending_on_load_lease(&self, lease: &PendingOnLoadExecutionLease) -> bool"
    ));
    let token_impl = impl_body(
        registry,
        "impl CallablePurgeToken {",
        "impl Drop for CallablePurgeToken",
    );
    assert_eq!(token_impl.matches("pub fn ").count(), 1);
    assert_eq!(token_impl.matches("pub fn matches_module(").count(), 1);
    assert!(token_impl.contains("pub fn matches_module(&self, module: &Atom) -> bool"));
    for (type_name, allowed_traits) in [
        ("CallableGenerationLease", &["std::fmt::Debug"][..]),
        ("PendingOnLoadExecutionLease", &["std::fmt::Debug"][..]),
        ("CallableGenerationRetry", &[][..]),
        ("OldCodeScanIdentity", &["std::fmt::Debug"][..]),
        ("CallablePurgeToken", &["Drop"][..]),
    ] {
        for line in registry
            .lines()
            .filter(|line| line.contains("impl ") && line.contains(&format!(" for {type_name}")))
        {
            assert!(
                allowed_traits.iter().any(|allowed| line.contains(allowed)),
                "{type_name} gained a forbidden trait surface: {line}"
            );
        }
    }

    assert_eq!(
        registry
            .matches("CallableGenerationAdmission::Callable(CallableGenerationLease {")
            .count(),
        3,
        "current, old, and aborted-old admission are the lease minting arms"
    );
    assert_eq!(
        registry
            .matches("Arc::new(CallableGenerationRecord {")
            .count(),
        3,
        "default single, selected single, and selected batch staging mint records"
    );
    assert_eq!(
        registry.matches("Some(CallableGenerationLease {").count(),
        1,
        "current-MFA admission is the only non-Fun lease minting arm"
    );
    assert_eq!(
        registry
            .matches("PrepareCallablePurge::Prepared(CallablePurgeToken {")
            .count(),
        1,
        "the CodeServer prepare transition solely mints purge tokens"
    );
    assert_eq!(
        registry.matches("Some(OldCodeScanIdentity {").count(),
        1,
        "the CodeServer solely mints opaque old-code scan identities"
    );
    assert_eq!(
        registry.matches("pub fn admit_local_fun(").count(),
        1,
        "one local-Fun admission authority remains"
    );
    let local_admission = registry
        .split_once("pub fn admit_local_fun(")
        .and_then(|(_, suffix)| suffix.split_once("pub fn admit_current_module("))
        .map(|(method, _)| method)
        .expect("bounded local-Fun admission method");
    assert!(!local_admission.contains("candidate"));
    assert!(!local_admission.contains("Arc<DreamModule>"));

    assert_eq!(interp.matches(".admit_local_fun(").count(), 1);
    assert_eq!(interp.matches(".admit_current_module(").count(), 1);
    assert_eq!(interp.matches(".old_code_scan_identity(").count(), 3);
    assert_eq!(drain.matches(".old_code_scan_identity(").count(), 1);
    assert_eq!(beam.matches("pub fn register_module(").count(), 1);
    assert_eq!(beam.matches("pub fn try_register_module(").count(), 1);
    assert_eq!(
        beam.matches("install_initial_support_modules(").count(),
        2,
        "scheduler construction invokes the sole activated support-batch installer"
    );
    let support_activation = impl_body(
        beam,
        "fn install_initial_support_modules(",
        "fn publish_module_registration(",
    );
    assert!(support_activation.contains("self.activate_portable_module_batch(modules)"));
    assert_eq!(
        beam.matches("fn stage_module_activation_batch(").count(),
        0,
        "embedded support modules use the joined callable and dispatch publication"
    );
    assert_eq!(
        beam.matches("pub(crate) fn try_register_dispatch_only_module(")
            .count(),
        0,
        "dispatch-only publication cannot bypass the composite registry"
    );
    assert_eq!(
        beam.matches("module: Arc<ActivatedExecutionModule>")
            .count(),
        3,
        "scheduler registration surfaces accept only activated execution owners"
    );
    assert_eq!(
        beam.matches("self.publish_module_registration(module, true)?;")
            .count(),
        1,
        "validated activated admission has one public dispatch and ETF publication"
    );
    assert_eq!(
        module_load
            .matches(".try_register_dispatch_only_module(")
            .count(),
        0,
        "completed transactional loading cannot publish a private mirror"
    );
    assert_eq!(
        fiber.matches(".try_register_dispatch_only_module(").count(),
        0,
        "the hidden fiber owner cannot use a dispatch-only registry seam"
    );
    assert_eq!(fiber.matches(".install_fiber_module(activated)").count(), 1);
    assert!(interp.contains(
        "enum ExecutionModuleOwnerKind {\n    Activated(Arc<ActivatedExecutionModule>),\n    Callable(CallableGenerationLease),\n    PendingOnLoad(PendingOnLoadExecutionLease),\n}"
    ));
    for projection in [
        "ExecutionModuleOwnerKind::Activated(module) => module.module(),",
        "ExecutionModuleOwnerKind::Callable(lease) => lease.module().module(),",
        "ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module().module(),",
        "ExecutionModuleOwnerKind::Activated(module) => module,",
        "ExecutionModuleOwnerKind::Callable(lease) => lease.module(),",
        "ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module(),",
    ] {
        assert_eq!(
            interp.matches(projection).count(),
            2,
            "the owner and dispatch borrow must project each exact owner kind: {projection}"
        );
    }
    assert_eq!(interp.matches("lease.module()").count(), 8);
    assert_eq!(interp.matches("old.matches_callable_lease(").count(), 1);
    assert_eq!(interp.matches("old.matches_direct_module(").count(), 3);
    assert_eq!(
        interp.matches("old.matches_pending_on_load_lease(").count(),
        1,
        "old-code scans must recognize the exact rejected on-load generation"
    );
    assert_eq!(
        interp.matches("Arc::clone(&self.record)").count(),
        3,
        "dispatch, catch, and shared execution handles are the record clones"
    );
    assert_eq!(
        interp.matches("record: Arc::clone(&self.0)").count(),
        1,
        "catch unwind has the fourth bounded shared-record clone"
    );
    assert_eq!(
        interp
            .matches("Arc::new(ExecutionModuleOwnerRecord {")
            .count(),
        3,
        "Activated, Callable, and PendingOnLoad constructors are the owner-record mints"
    );
    assert_eq!(
        interp.matches("ExecutionModuleOwner::callable(").count(),
        2,
        "the cfg-exclusive legacy and selected local-Fun adapters each retain the admitted lease"
    );
    let legacy_local_admission = interp
        .split_once("pub(crate) fn acquire_local_fun_generation(")
        .and_then(|(_, suffix)| suffix.split_once("struct SelectedFunDispatchMetadata"))
        .map(|(body, _)| body)
        .expect("bounded legacy local-Fun admission adapter");
    assert_eq!(
        legacy_local_admission.matches(".admit_local_fun(").count(),
        1
    );
    assert_eq!(
        legacy_local_admission
            .matches("ExecutionModuleOwner::callable(lease)")
            .count(),
        1
    );
    let selected_local_admission = interp
        .split_once("fn acquire_selected_local_fun_generation(")
        .and_then(|(_, suffix)| suffix.split_once("/// Admit one external `fun M:F/A`"))
        .map(|(body, _)| body)
        .expect("bounded selected local-Fun admission adapter");
    assert_eq!(
        selected_local_admission
            .matches(
                ".admit_local_fun_identity(metadata.module.atom(), metadata.new_uniq.as_ref())"
            )
            .count(),
        1
    );
    assert_eq!(
        selected_local_admission
            .matches("ExecutionModuleOwner::callable(lease)")
            .count(),
        1
    );
    assert!(!selected_local_admission.contains("FunClosure"));
    assert!(!selected_local_admission.contains("ExecutionModuleOwner::activated"));
    assert_eq!(
        interp
            .matches("ExecutionModuleOwner::pending_on_load(")
            .count(),
        4,
        "legacy callback entry plus the cfg-exclusive direct hooks retain pending leases"
    );
    let direct_on_load =
        "if module_name == \"erlang\" && func_name == \"call_on_load_function\" && arity == 1";
    assert_eq!(interp.matches(direct_on_load).count(), 2);
    assert_eq!(
        interp
            .matches(
                "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"call_on_load_function\" && arity == 1",
            )
            .count(),
        1,
        "selected direct on-load entry retains its pending generation"
    );
    assert_eq!(
        interp
            .matches(
                "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"erlang\" && func_name == \"call_on_load_function\" && arity == 1",
            )
            .count(),
        1,
        "legacy direct on-load entry remains cfg-exclusive"
    );
    assert_eq!(
        interp
            .matches("fn activated(module: Arc<ActivatedExecutionModule>)")
            .count(),
        1,
        "the activated owner has one private constructor"
    );
    assert_eq!(
        interp
            .matches("fn callable(lease: CallableGenerationLease)")
            .count(),
        1,
        "the callable owner has one private constructor"
    );
    assert_eq!(
        interp
            .matches("kind: ExecutionModuleOwnerKind::Callable(lease)")
            .count(),
        1,
        "the private constructor has one Callable variant construction"
    );
    assert_eq!(
        interp
            .matches("fn pending_on_load(lease: PendingOnLoadExecutionLease)")
            .count(),
        1,
        "the pending on-load owner has one private constructor"
    );
    assert_eq!(
        interp
            .matches("kind: ExecutionModuleOwnerKind::Activated(module)")
            .count(),
        1,
        "the private constructor has one Activated variant construction"
    );
    assert_eq!(
        interp
            .matches("kind: ExecutionModuleOwnerKind::PendingOnLoad(lease)")
            .count(),
        1,
        "the private constructor has one PendingOnLoad variant construction"
    );
    assert_eq!(
        interp
            .matches(".map(ExecutionModuleOwner::callable)")
            .count(),
        1,
        "external-fun current admission has one callable owner construction"
    );
    assert_eq!(
        interp
            .matches("impl std::ops::Deref for ExecutionModuleDispatchBorrow")
            .count(),
        1,
        "only the bounded dispatch borrow dereferences to module metadata"
    );
    assert_eq!(interp.matches(".direct_module()").count(), 0);

    for holder in [
        "return_module: Option<ExecutionModuleOwner>",
        "dispatch_module: Option<ExecutionModuleOwner>",
        "handler_owner: Option<ExecutionModuleOwner>",
        "target_owner: Option<ExecutionModuleOwner>",
        "ho_caller_modules: Vec<ExecutionModuleOwner>",
        "module_catch_stack: Vec<ExecutionModuleCatchOwner>",
    ] {
        assert_eq!(
            interp.matches(holder).count(),
            1,
            "the structural holder {holder} must remain unique"
        );
    }
    assert_eq!(interp.matches("Option<ExecutionModuleOwner>").count(), 7);
    assert_eq!(interp.matches("Vec<ExecutionModuleOwner>").count(), 1);
    assert_eq!(interp.matches("Vec<ExecutionModuleCatchOwner>").count(), 1);
    assert_eq!(
        interp
            .matches(
                "#[cfg(feature = \"term-heap-kernel-migration\")]\n                let pending = usize::from(self.pending_callable_admission_root.is_some());",
            )
            .count(),
        1,
        "selected root census retains the callable-admission root without legacy HO roots"
    );
    assert_eq!(
        interp
            .matches("pending_callable_admission: Option<PendingCallableAdmissionRetry>")
            .count(),
        1
    );
    assert_eq!(
        interp
            .matches("pending_callable_admission_root: Option<ProcessWord>")
            .count(),
        2,
        "cfg-exclusive heap modes each declare the selected process-word root"
    );
    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub pending_callable_admission_root: Option<ProcessWord>"
    ));
    assert!(interp.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pending_callable_admission_root: Option<ProcessWord>"
    ));
    assert!(interp.contains("struct ExecutionModuleOwner {"));
    assert!(!interp.contains("pub struct ExecutionModuleOwner {"));
    assert!(!interp.contains("impl Clone for ExecutionModuleOwner"));
    assert!(!interp.contains("impl Copy for ExecutionModuleOwner"));

    assert!(
        interp_code_service.contains(
            "pub struct LoadBinaryPurgeClient {\n    inner: Arc<LoadBinaryPurgeInner>,\n}"
        )
    );
    assert!(
        interp_code_service.contains(
            "pub struct LoadBinaryPurgeService {\n    inner: Arc<LoadBinaryPurgeInner>,\n}"
        )
    );
    for control in ["LoadBinaryPurgeClient", "LoadBinaryPurgeService"] {
        let prefix = declaration_prefix(interp_code_service, &format!("pub struct {control}"));
        assert!(!prefix.contains("Clone"), "{control} gained Clone");
        assert!(!prefix.contains("Copy"), "{control} gained Copy");
        assert!(!interp_code_service.contains(&format!("impl Clone for {control}")));
        assert!(!interp_code_service.contains(&format!("impl Copy for {control}")));
    }
    assert_eq!(
        interp_code_service
            .matches("Arc::new(LoadBinaryPurgeInner {")
            .count(),
        1,
        "one private constructor mints the coupled load-binary control"
    );
    assert_eq!(
        interp_code_service
            .matches("fn wait_for_existing_purge(")
            .count(),
        3,
        "inner, client, and service expose the one exact existing-purge handoff"
    );
    assert_eq!(
        interp_code_service
            .matches("fn service_owned_existing_purge_future(")
            .count(),
        1,
        "one process future observes a service-owned existing purge"
    );
    assert_eq!(
        interp
            .matches(".service_owned_existing_purge_future()")
            .count(),
        2,
        "initial classifier and prepare-race paths share the terminal future"
    );
    assert_eq!(interp_code_service.matches("client_alive").count(), 0);
    assert_eq!(
        interp_code_service
            .matches("LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD")
            .count(),
        6,
        "requester death is coupled to the existing-purge decision atomic"
    );
    assert!(interp_code_service.contains("(LOAD_BINARY_NEEDS_PURGE, LOAD_BINARY_ABORT)"));
    assert!(interp_code_service.contains(
        ".compare_exchange(\n                LOAD_BINARY_WAITING_EXISTING_PURGE,\n                LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD,"
    ));
    assert!(interp_code_service.contains(
        "compare_exchange_weak(\n                observed,\n                LOAD_BINARY_ABORT,"
    ));
    assert_eq!(
        interp_code_service
            .matches("fn submit_load_binary(")
            .count(),
        1,
        "the interpreter exposes one specialized load-binary submission"
    );
    assert_eq!(
        sched_code_service.matches("fn submit_load_binary(").count(),
        1,
        "the scheduler implements the specialized submission once"
    );
    assert_eq!(interp.matches(".submit_load_binary(").count(), 1);
    assert_eq!(
        interp.matches("service.submit(caller, operation)").count(),
        1
    );
    assert!(interp.contains(
        "CodeServiceOperation::LoadBinary {\n                        module,\n                        filename,\n                        binary,\n                    } =>"
    ));
    assert_eq!(
        sched_code_service
            .matches("LOAD_BINARY_PURGE_REQUIRED_MARKER")
            .count(),
        1,
        "the retained code operation emits one private marker"
    );
    assert_eq!(
        interp
            .matches("fn finish_pending_load_binary_purge(")
            .count(),
        1,
        "slot entry has one structural marker/final-result consumer"
    );
    assert_eq!(
        sched_code_service
            .matches(".load_binary_stage_state(")
            .count(),
        2,
        "initial and stage-race checks share the exact classifier"
    );
    assert_eq!(
        registry
            .matches("LoadBinaryStageState::PurgePending(CallableGenerationRetry {")
            .count(),
        1,
        "Pending classification carries the exact existing attempt observer"
    );
    assert_eq!(
        registry
            .matches("LoadBinaryStageState::PurgeKilling(CallableGenerationRetry {")
            .count(),
        1,
        "Killing classification carries the exact existing attempt observer"
    );
    assert_eq!(
        sched_code_service
            .matches("LoadBinaryStageState::PurgePending(retry)")
            .count(),
        2
    );
    assert_eq!(
        sched_code_service
            .matches("LoadBinaryStageState::PurgeKilling(retry)")
            .count(),
        2
    );
    assert_eq!(
        process.matches("pub purpose: PendingPurgePurpose").count(),
        1,
        "one typed purpose is coupled to every parked purge scan"
    );
    assert_eq!(
        interp
            .matches("dreamvm_process::PendingPurgePurpose::Return(")
            .count(),
        4,
        "ordinary and accepted failed-on-load preparation plus both terminal arms retain return shape"
    );
    assert_eq!(
        interp
            .matches("dreamvm_process::PendingPurgePurpose::ResumeLoadBinary")
            .count(),
        4,
        "load-binary purpose is confined to admission and terminal routing"
    );
    assert_eq!(
        interp.matches("drain_deferred_hard_signals").count(),
        4,
        "one structural flag carries the local hard-scan signal-drain obligation"
    );

    let final_signal_barrier = rust_item(interp, "pub fn has_retained_load_binary_signal_barrier(");
    assert!(final_signal_barrier.contains(
        "PendingLoadBinaryPurge::AwaitingFinal {\n                        drain_deferred_hard_signals: true,"
    ));
    assert!(!final_signal_barrier.contains("PendingLoadBinaryPurge::Initial"));
    assert!(!final_signal_barrier.contains("control."));

    let interrupt = rust_item(drain, "pub(crate) fn interrupt_trap_with_exit_signal(");
    assert!(interrupt.contains(
        "!process.has_pending_fatal_exit()\n                    || (scan.is_hard\n                        && scan.purpose == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary)"
    ));
    assert!(interrupt.contains("task.interp.has_retained_load_binary_signal_barrier()"));
    let preserved_trap = cfg_block(
        interrupt,
        "if surviving_purge_in_flight || surviving_load_binary_final",
    );
    assert_eq!(
        preserved_trap.matches("publish_pending_trap(pid)").count(),
        1,
        "the exact retained load-binary barrier republishes one existing trap"
    );
    assert!(preserved_trap.contains("return;"));
    for forbidden in [
        "take_pending_trap_for_terminal",
        "fold_parked_signals",
        ".abort(",
        "pending_trap = None",
    ] {
        assert!(
            !preserved_trap.contains(forbidden),
            "the retained barrier must not consume authority through `{forbidden}`"
        );
    }
    assert_ordered(
        interrupt,
        &[
            "if surviving_purge_in_flight || surviving_load_binary_final",
            "with_resident(pid, |p| p.has_pending_fatal_exit())",
            "take_pending_trap_for_terminal(pid)",
            "fold_parked_signals(pid)",
        ],
        "retained load-binary trap preservation precedes the generic fatal terminal",
    );

    let run_slot = rust_item(interp, "fn run_slot<const JIT: bool>(");
    assert!(run_slot.contains(
        "let defer_load_binary_hard_signals = drain_load_binary_hard_signals\n            || (pending_purge_scan\n                && matches!(\n                    self.process.pending_load_binary_purge.as_ref(),\n                    Some(PendingLoadBinaryPurge::Initial(_))"
    ));
    let selected_early_drain = cfg_block(run_slot, "if !inline_apply");
    assert!(selected_early_drain.contains("&& !defer_load_binary_hard_signals"));
    assert_eq!(selected_early_drain.matches("drain_signals(").count(), 1);
    let final_signal_drain = cfg_block(run_slot, "if drain_load_binary_hard_signals");
    assert_eq!(final_signal_drain.matches("drain_signals(").count(), 1);
    assert_ordered(
        run_slot,
        &[
            "let pending_purge_scan = self.has_pending_purge_scan();",
            "let drain_load_binary_hard_signals = self",
            "if !inline_apply",
            "if pending_purge_scan && let Some(future) = self.finish_pending_purge_scan()",
            "if let Some(future) = self.finish_pending_load_binary_purge()",
            "if drain_load_binary_hard_signals",
            "let deferred_message =",
        ],
        "slot entry retains the scan and final barriers before draining signals or dispatching bytecode",
    );

    let settle_load_binary = rust_item(interp, "fn settle_load_binary_purge(");
    assert_ordered(
        settle_load_binary,
        &[
            "control.continue_after_purge()",
            "let future = control.completion_future();",
            "PendingLoadBinaryPurge::AwaitingFinal {",
            "drain_deferred_hard_signals,",
            "future",
        ],
        "the process decides once and retains its exact final completion before parking",
    );

    let install_single = rust_item(sched_code_service, "fn install_single_code_operation(");
    assert_ordered(
        install_single,
        &[
            "self.commit_code_service_candidates(vec![staged])",
            "self.finish_code_operation(reply);",
        ],
        "the code service publishes the retained candidate before completing the caller",
    );
    let commit_candidates = rust_item(sched_code_service, "fn commit_code_service_candidates(");
    assert_ordered(
        commit_candidates,
        &[
            ".commit_staged_modules_for_publication(tokens)",
            ".register_batch(activated, true)",
            ".finish_generation_publication(generation_receipt)",
            "Ok(())",
        ],
        "generation and dispatch publication seal before the retained completion",
    );
    let complete_operation = rust_item(sched_code_service, "fn complete_taken_code_operation(");
    assert_eq!(
        complete_operation.matches("control.complete(").count(),
        4,
        "test-observable and ordinary cfg twins complete the default or selected owner exactly once"
    );

    let run_one_slot = rust_item(run_loop, "fn run_one_slot(");
    assert_eq!(
        run_one_slot
            .matches(".seed_activated_dispatch_module(")
            .count(),
        2,
        "the selected and default slot drivers each seed their exact activated owner"
    );
    let selected_slot = cfg_block(
        run_one_slot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                {\n                    task.with_optional_lexical_semantic_workspace(",
    );
    assert_eq!(
        selected_slot
            .matches("interp.seed_activated_dispatch_module(Arc::clone(home_module));")
            .count(),
        1,
        "the selected slot seeds the task's borrowed activated home owner"
    );
    assert_eq!(
        selected_slot
            .matches("task.interp.seed_activated_dispatch_module")
            .count(),
        0
    );
    let default_slot = cfg_block(
        run_one_slot,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n                {\n                let mut resident_backend = active_kernel.resident_callback_backend();",
    );
    assert_eq!(
        default_slot
            .matches(".seed_activated_dispatch_module(Arc::clone(&task.module));")
            .count(),
        1,
        "the default slot seeds the task's activated module owner"
    );
    assert_eq!(
        default_slot
            .matches("interp.seed_activated_dispatch_module(Arc::clone(home_module));")
            .count(),
        0
    );
    assert!(interp.contains(
        "#[doc(hidden)]\n    pub fn return_module(&self) -> Option<&DreamModule> {\n        self.return_module\n            .as_ref()\n            .map(ExecutionModuleOwner::module)\n    }"
    ));
    assert!(interp.contains(
        "#[doc(hidden)]\n    pub fn current_dispatch_module(&self) -> Option<&DreamModule> {\n        self.dispatch_module\n            .as_ref()\n            .map(ExecutionModuleOwner::module)\n            .or_else(|| self.module.as_deref().map(ActivatedExecutionModule::module))\n    }"
    ));
    assert!(interp.contains(
        "#[doc(hidden)]\n    pub fn seed_activated_dispatch_module(&mut self, module: Arc<ActivatedExecutionModule>) {\n        if self.module.is_none() {\n            self.module = Some(Arc::clone(&module));\n        }\n        if self.dispatch_module.is_none() {\n            self.dispatch_module = Some(ExecutionModuleOwner::activated(module));\n        }\n    }"
    ));
    assert_eq!(beam.matches(".return_module()").count(), 0);
    assert_eq!(beam.matches(".return_activated_module()").count(), 2);
    assert_eq!(beam.matches(".current_dispatch_module()").count(), 0);
    assert_eq!(
        beam.matches(".current_dispatch_activated_module()").count(),
        2
    );
    assert_eq!(
        break_info
            .matches(".current_dispatch_activated_module()")
            .count(),
        1
    );
    assert_eq!(
        crashdump
            .matches(".current_dispatch_activated_module()")
            .count(),
        1
    );
    assert_eq!(
        run_loop
            .matches(".current_dispatch_activated_module()")
            .count(),
        6
    );
    assert!(run_one_slot.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n            let mut post_long_schedule_mfa = long_schedule_timing_on.then(|| {\n                task.interp\n                    .current_dispatch_activated_module()\n                    .and_then(|module| selected_system_monitor_mfa_at_ip(module, post_slot_ip))\n            });"
    ),
    "selected long-schedule reporting reads the exact activated dispatch owner"
    );
    assert_eq!(interp.matches("Arc::new(target_module.clone())").count(), 0);
    assert_eq!(
        interp.matches("Some(Arc::new(cur_module.clone()))").count(),
        0
    );
    assert_eq!(interp.matches("ExecutionModuleOwner::direct(").count(), 0);

    let external_fun_admission = interp
        .split_once("fn acquire_external_fun_generation(")
        .and_then(|(_, suffix)| {
            suffix.split_once("fn prepare_apply2_dispatch<P: SchedulingPolicy>(")
        })
        .map(|(body, _)| body)
        .expect("bounded external Fun admission");
    assert_eq!(
        external_fun_admission
            .matches(".admit_current_module(module.atom())")
            .count(),
        1
    );
    assert_eq!(
        external_fun_admission
            .matches(".map(ExecutionModuleOwner::callable)")
            .count(),
        1
    );
    assert!(!external_fun_admission.contains("acquire_current_for_dispatch"));
    assert!(!external_fun_admission.contains("ExecutionModuleOwner::activated"));

    let dispatcher_seed = interp
        .split_once("pub fn new(\n        process: &'a mut ProcessImpl<P>")
        .and_then(|(_, suffix)| suffix.split_once("process\n            .bif_table"))
        .map(|(body, _)| body)
        .expect("bounded activated Dispatcher seed");
    assert!(
        dispatcher_seed
            .contains("process\n                .dispatch_module\n                .take()")
    );
    assert!(!dispatcher_seed.contains("Arc::new("));
    assert!(!dispatcher_seed.contains("ExecutionModuleOwner::direct"));

    for (needle, allowlist) in [
        (
            "CallableGenerationLease",
            expected(&[
                ("crates/dreamvm-code-server/src/lib.rs", 1),
                ("crates/dreamvm-code-server/src/registry.rs", 12),
                ("crates/dreamvm-interp/src/lib.rs", 3),
            ]),
        ),
        (
            "CallablePurgeToken",
            expected(&[
                ("crates/dreamvm-code-server/src/lib.rs", 2),
                ("crates/dreamvm-code-server/src/purger.rs", 2),
                ("crates/dreamvm-code-server/src/registry.rs", 31),
                (
                    "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
                    2,
                ),
                ("crates/dreamvm-interp/src/lib.rs", 6),
            ]),
        ),
        (
            "OldCodeScanIdentity",
            expected(&[
                ("crates/dreamvm-code-server/src/lib.rs", 1),
                ("crates/dreamvm-code-server/src/registry.rs", 6),
                ("crates/dreamvm-interp/src/lib.rs", 5),
            ]),
        ),
        (
            ".admit_local_fun(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            ".admit_local_fun_identity(",
            expected(&[
                ("crates/dreamvm-code-server/src/registry.rs", 1),
                ("crates/dreamvm-interp/src/lib.rs", 1),
            ]),
        ),
        (
            ".admit_current_module(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            ".old_code_scan_identity(",
            expected(&[
                ("crates/dreamvm-interp/src/lib.rs", 3),
                ("crates/dreamvm-sched/src/process_kernel.rs", 4),
                ("crates/dreamvm-sched/src/run_loop/drain.rs", 1),
            ]),
        ),
        (
            ".try_register_module(",
            expected(&[("crates/dreamvm-sched/src/beam.rs", 1)]),
        ),
        (".try_register_dispatch_only_module(", expected(&[])),
        (
            "old.matches_callable_lease(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            "old.matches_direct_module(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 3)]),
        ),
        ("pending_callable_admission_root_count()", expected(&[])),
        (
            "pending_callable_admission_root.as_mut()",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            "pending_callable_admission_root",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 19)]),
        ),
        (
            ".prepare_old_callable_purge(",
            expected(&[
                (
                    "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
                    1,
                ),
                ("crates/dreamvm-interp/src/lib.rs", 1),
            ]),
        ),
        (
            ".abort_old_callable_purge(",
            expected(&[
                (
                    "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
                    1,
                ),
                ("crates/dreamvm-interp/src/lib.rs", 1),
            ]),
        ),
        (
            ".complete_old_callable_purge(",
            expected(&[
                (
                    "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
                    1,
                ),
                ("crates/dreamvm-interp/src/lib.rs", 1),
            ]),
        ),
        (
            ".claim_hard_callable_purge(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 2)]),
        ),
        (
            ".validate_pending_callable_purge(",
            expected(&[
                (
                    "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
                    2,
                ),
                ("crates/dreamvm-interp/src/lib.rs", 1),
            ]),
        ),
        (
            ".validate_killing_callable_purge(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            ".submit_load_binary(",
            expected(&[("crates/dreamvm-interp/src/lib.rs", 1)]),
        ),
        (
            ".load_binary_stage_state(",
            expected(&[("crates/dreamvm-sched/src/code_service.rs", 2)]),
        ),
        (
            "load_binary_purge_control(",
            expected(&[
                ("crates/dreamvm-interp/src/code_service.rs", 1),
                ("crates/dreamvm-sched/src/code_service.rs", 1),
            ]),
        ),
    ] {
        assert_eq!(
            production_census(workspace, needle),
            allowlist,
            "production caller census changed for {needle}"
        );
    }
    assert_eq!(registry.matches("fn clear_old_generation(").count(), 1);
    assert_eq!(registry.matches("self.clear_old_generation(").count(), 2);
    assert!(!registry.contains("pub fn clear_old_generation("));

    let mut all_paths = Vec::new();
    rust_sources(&workspace.join("crates"), &mut all_paths);
    let all_production = all_paths
        .iter()
        .map(|path| {
            let source = fs::read_to_string(path).expect("workspace Rust source");
            let mut production = strip_cfg_test_modules(source);
            if path.ends_with("crates/dreamvm-code-server/src/registry.rs") {
                production = strip_cfg_test_item(
                    &production,
                    "pub(crate) fn complete_old_callable_purge_for_test",
                );
            }
            production
        })
        .collect::<Vec<_>>();
    for forbidden in [
        "pub fn remove_old(",
        ".remove_old(",
        "lease.module().clone()",
        "Arc::new(lease.module()",
        "Arc::clone(lease.module()",
        "Arc::from(lease.module()",
        "lease.module().to_owned()",
        "DreamModule::clone(lease.module()",
    ] {
        assert!(
            all_production
                .iter()
                .all(|source| !source.contains(forbidden)),
            "callable-generation authority must not contain {forbidden}"
        );
    }
    for path in all_paths
        .iter()
        .filter(|path| path.starts_with(workspace.join("crates/dreamvm-ir/src")))
    {
        let source = fs::read_to_string(path).expect("IR Rust source");
        for authority in [
            "CallableGenerationLease",
            "CallablePurgeToken",
            "OldCodeScanIdentity",
        ] {
            assert!(
                !source.contains(authority),
                "IR source {} must not contain {authority}",
                path.display()
            );
        }
    }
}
