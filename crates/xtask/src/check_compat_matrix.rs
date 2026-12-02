//! `cargo xtask check-compat-matrix` -- cross-check
//! `docs/reference/beam-compat-matrix.md` against DREAM's BIF inventory,
//! `dreamvm-core-exec` / `dreamvm` runtime intercepts, and `dreamvm-host-runtime`
//! hosted OTP services.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use dreamvm_core_bif::{CORE_BIF_TABLE, CoreBifRegistration, CoreBifRegistry};

use crate::check_bif_duplicates::{
    exec_port_intercept_mfas, read_exec_sources, retain_linked_core_bifs,
};
use crate::workspace::{rust_files_where, workspace_root};

/// Internal modules excluded from the "missing matrix entry" check.
const INTERNAL_MODULES: &[&str] = &[
    "__dreamvm_host",
    "__dreamvm_grain_host",
    // The dirty-call continuation `dreamvm-nif` traps into while a dirty
    // worker runs (`typed_bif::DIRTY_TYPED_PARK_MOD`).
    "__dreamvm_dirty_typed_park",
    "dreamvm_internal",
    "dreamvm_boot_driver",
    "erts_internal",
    "erts_debug",
    "erts_code_purger",
];

/// Entry point for `cargo xtask check-compat-matrix`.
pub fn cmd_check_compat_matrix() -> Result<(), String> {
    let _ = retain_linked_core_bifs();
    let workspace_root = workspace_root()?;
    let matrix_path = workspace_root
        .join("docs")
        .join("reference")
        .join("beam-compat-matrix.md");

    if !matrix_path.exists() {
        return Err(format!(
            "compat matrix not found at {}",
            matrix_path.display()
        ));
    }

    let matrix_source = std::fs::read_to_string(&matrix_path)
        .map_err(|e| format!("could not read {}: {e}", matrix_path.display()))?;
    let (matrix_modules, parse_problems) = parse_matrix_modules(&matrix_source);

    let bif_modules = collect_bif_modules(&workspace_root)?;
    let exec_modules = collect_exec_modules(&workspace_root)?;
    let hosted_modules = collect_hosted_modules(&workspace_root)?;

    let mut impl_modules: HashSet<String> = bif_modules;
    impl_modules.extend(exec_modules);
    impl_modules.extend(hosted_modules);

    let mut findings: Vec<String> = Vec::new();
    let rel_matrix = matrix_path
        .strip_prefix(&workspace_root)
        .unwrap_or(&matrix_path)
        .display()
        .to_string();

    findings.extend(
        parse_problems
            .into_iter()
            .map(|problem| format!("{rel_matrix}:{problem}")),
    );
    check_missing_matrix_rows(&impl_modules, &matrix_modules, &rel_matrix, &mut findings);
    check_stale_matrix_rows(&matrix_modules, &impl_modules, &rel_matrix, &mut findings);
    check_status_mismatch(&matrix_modules, &impl_modules, &rel_matrix, &mut findings);

    if findings.is_empty() {
        eprintln!(
            "check-compat-matrix: ok ({} matrix modules, {} impl modules (bif+exec+hosted); no drift)",
            matrix_modules.len(),
            impl_modules.len(),
        );
        Ok(())
    } else {
        for f in &findings {
            eprintln!("{f}");
        }
        Err(format!(
            "{} compat-matrix finding(s) -- update docs/reference/beam-compat-matrix.md",
            findings.len()
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatrixStatus {
    HasImpl,
    Stubbed,
    AutoLoaded,
    Unimplemented,
}

impl MatrixStatus {
    pub(crate) fn claims_native_impl(self) -> bool {
        matches!(self, MatrixStatus::HasImpl | MatrixStatus::Stubbed)
    }

    pub(crate) fn claims_no_native_impl(self) -> bool {
        matches!(self, MatrixStatus::AutoLoaded | MatrixStatus::Unimplemented)
    }
}

/// Classifies a matrix status cell: an exact status label, optionally
/// followed by a parenthesised qualifier (`auto-loaded (verify)`). `None`
/// means the cell is not a recognized status.
pub(crate) fn classify_status(raw: &str) -> Option<MatrixStatus> {
    let label = match raw.split_once(" (") {
        Some((label, qualifier)) if qualifier.ends_with(')') => label,
        Some(_) => return None,
        None => raw,
    };
    match label.to_lowercase().as_str() {
        "unimplemented" => Some(MatrixStatus::Unimplemented),
        "auto-loaded" => Some(MatrixStatus::AutoLoaded),
        "stubbed" | "partial/stubbed" => Some(MatrixStatus::Stubbed),
        "faithful" | "partial" | "partial/faithful" | "experimental" | "native" | "supported"
        | "dream-internal" | "verify" => Some(MatrixStatus::HasImpl),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MatrixRow {
    pub line: usize,
    pub module: String,
    pub status: MatrixStatus,
    pub raw_status: String,
}

/// Parses the module rows of the matrix. The second value lists rows that
/// cannot be trusted (`<line>: ...`): malformed module cells, repeated
/// modules and unrecognized statuses. The first row of a module is the one
/// every later row is compared with, even when its own status is invalid.
pub(crate) fn parse_matrix_modules(source: &str) -> (HashMap<String, MatrixRow>, Vec<String>) {
    let mut result: HashMap<String, MatrixRow> = HashMap::new();
    let mut first_line: HashMap<&str, usize> = HashMap::new();
    let mut problems = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let lineno = idx + 1;
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cells.len() < 4 {
            continue;
        }
        let (module_cell, status_cell) = (cells[1], cells[2]);
        if !module_cell.starts_with('`') || !module_cell.ends_with('`') {
            continue;
        }
        let Some(module_name) = module_cell
            .strip_prefix('`')
            .and_then(|cell| cell.strip_suffix('`'))
            .filter(|name| !name.is_empty())
        else {
            problems.push(format!(
                "{lineno}: MALFORMED -- module cell {module_cell:?} has no module name"
            ));
            continue;
        };
        if !is_erlang_module_name(module_name) {
            continue;
        }
        if let Some(first) = first_line.get(module_name) {
            problems.push(format!(
                "{lineno}: DUPLICATE -- `{module_name}` already has a row at line {first}"
            ));
            continue;
        }
        first_line.insert(module_name, lineno);
        let Some(status) = classify_status(status_cell) else {
            problems.push(format!(
                "{lineno}: UNKNOWN STATUS -- `{module_name}` has status {status_cell:?}, \
                 which is not a status the matrix defines"
            ));
            continue;
        };
        result.insert(
            module_name.to_string(),
            MatrixRow {
                line: lineno,
                module: module_name.to_string(),
                status,
                raw_status: status_cell.to_string(),
            },
        );
    }
    (result, problems)
}

fn is_erlang_module_name(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut chars = s.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && first != '_' {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub(crate) fn collect_bif_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    let mut modules = HashSet::new();

    for entry in CORE_BIF_TABLE {
        if is_erlang_module_name(entry.module) {
            modules.insert(entry.module.to_string());
        }
    }
    for entry in CoreBifRegistry::contrib_bif_entries() {
        if is_erlang_module_name(entry.module) {
            modules.insert(entry.module.to_string());
        }
    }
    for reg in inventory::iter::<CoreBifRegistration>() {
        if is_erlang_module_name(reg.module) {
            modules.insert(reg.module.to_string());
        }
    }
    for entry in dreamvm_bif_io::core_inet::CORE_INET_BIF_TABLE {
        if is_erlang_module_name(entry.module) {
            modules.insert(entry.module.to_string());
        }
    }

    let crates_dir = workspace_root.join("crates");
    let candidate_files = rust_files_where(&crates_dir, |text| {
        text.contains("module")
            || text.contains("CoreBifRegistration")
            || text.contains("cbif")
            || text.contains("register_bif!")
            || text.contains("stateless_bif!")
    })?;

    for file_path in candidate_files {
        if should_skip_path(&file_path) {
            continue;
        }
        let source = std::fs::read_to_string(&file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;
        for module in extract_bif_modules_from_source(&source) {
            modules.insert(module);
        }
    }

    Ok(modules)
}

fn collect_exec_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    let mut modules = HashSet::new();
    let exec_source = read_exec_sources(workspace_root)?;
    for (m, _, _) in exec_port_intercept_mfas(&exec_source)? {
        modules.insert(m);
    }
    modules.extend(extract_exec_module_guards(&exec_source));

    let vm_src = workspace_root.join("crates/dreamvm-host-runtime/src");
    if vm_src.is_dir() {
        for file in rust_files_where(&vm_src, |_| true)? {
            if should_skip_path(&file) {
                continue;
            }
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("could not read {}: {e}", file.display()))?;
            modules.extend(extract_exec_module_guards(&text));
            for m in extract_bif_modules_from_source(&text) {
                modules.insert(m);
            }
        }
    }

    // `application` and `auth` run real OTP `.beam` bytecode whenever OTP's
    // `application_controller` / `auth` server is booted; their non-AC fallback
    // shims do not turn those rows from `auto-loaded` into native shadows.
    modules.remove("application");
    modules.remove("auth");
    Ok(modules)
}

fn collect_hosted_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    let mut modules = HashSet::new();
    if workspace_root
        .join("crates/dreamvm-runner/src/heart_cmd.rs")
        .is_file()
    {
        modules.insert("heart".to_string());
    }
    let core_vm_path = workspace_root.join("crates/dreamvm-host-runtime/src/core_vm.rs");
    let core_vm = std::fs::read_to_string(&core_vm_path)
        .map_err(|e| format!("could not read {}: {e}", core_vm_path.display()))?;
    if core_vm.contains("ensure_kernel_io") {
        modules.insert("standard_error".to_string());
    }
    // `gen_tcp` and `gen_udp` run OTP's own modules over DREAM's native
    // `tcp_inet` and `udp_inet` port drivers.
    if workspace_root
        .join("crates/dreamvm-bif-io/src/port/inet/mod.rs")
        .is_file()
    {
        modules.insert("gen_tcp".to_string());
        modules.insert("gen_udp".to_string());
    }
    Ok(modules)
}

fn should_skip_path(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy());
    if stem
        .as_deref()
        .is_some_and(|s| s == "tests" || s.ends_with("_tests"))
    {
        return true;
    }
    path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s == "tests"
            || s == "benches"
            || s == "dreamvm-bif-macro"
            || s == "xtask"
            || s == "dreamvm-test-support"
            || s == "dreamvm-test"
            || s == "dreamvm-acceptance"
    })
}

pub(crate) fn extract_bif_modules_from_source(source: &str) -> Vec<String> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0usize;
    let mut test_block_depth: u32 = 0;
    let mut entering_test_block = false;
    let mut registry_depth: i32 = 0;
    let mut in_registry = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "#[cfg(test)]" {
            entering_test_block = true;
            i += 1;
            continue;
        }
        if entering_test_block {
            if trimmed.starts_with("mod ") && trimmed.ends_with('{') {
                test_block_depth += 1;
            }
            entering_test_block = false;
            i += 1;
            continue;
        }
        if test_block_depth > 0 {
            for ch in trimmed.chars() {
                match ch {
                    '{' => test_block_depth += 1,
                    '}' => test_block_depth = test_block_depth.saturating_sub(1),
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("//") {
            i += 1;
            continue;
        }

        if let Some((path, _)) = trimmed.split_once('!')
            && matches!(
                path.trim().split("::").last(),
                Some("bif_module" | "register_bif" | "stateless_bif")
            )
        {
            let macro_name = path.trim().split("::").last().unwrap_or_default();
            let mut block = trimmed.to_string();
            while !block.contains(';') && i + 1 < lines.len() {
                i += 1;
                block.push(' ');
                block.push_str(lines[i].trim());
            }
            let extracted = if macro_name == "bif_module" {
                extract_module_from_default_declaration(&block)
            } else {
                extract_module_from_register_bif(&block)
            };
            if let Some(module) = extracted
                && is_erlang_module_name(&module)
            {
                result.push(module);
            }
            i += 1;
            continue;
        }

        if trimmed.starts_with("#[bif(") || trimmed.starts_with("#[dreamvm_bif_macro::bif(") {
            let mut block = trimmed.to_string();
            let mut j = i + 1;
            if !block.contains(")]") {
                while j < lines.len() {
                    let next = lines[j].trim();
                    block.push(' ');
                    block.push_str(next);
                    j += 1;
                    if next.contains(")]") {
                        break;
                    }
                }
            }
            i = j;
            if let Some(m) = extract_module_from_bif_attr(&block)
                && is_erlang_module_name(&m)
            {
                result.push(m);
            }
            continue;
        }

        if is_bif_registry_or_entry_start(trimmed) {
            in_registry = true;
            registry_depth = delimiter_delta(trimmed);
        } else if in_registry {
            registry_depth += delimiter_delta(trimmed);
        }

        if in_registry
            && let Some(m) = extract_module_from_struct_field(trimmed)
            && is_erlang_module_name(&m)
        {
            result.push(m);
        }

        if in_registry && registry_depth <= 0 && (trimmed.ends_with(';') || trimmed.ends_with('}'))
        {
            in_registry = false;
            registry_depth = 0;
        }

        i += 1;
    }

    result.sort();
    result.dedup();
    result
}

pub(crate) fn extract_exec_module_guards(source: &str) -> Vec<String> {
    let mut result = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        for op in [
            "module_name != \"",
            "module_name == \"",
            "mname == \"",
            "mname != \"",
            "mod_name == \"",
            "m == \"",
        ] {
            // `op` must start an identifier: `item == "tracer"` is not `m == "tracer"`.
            let at_word_start = |pos: usize| {
                !trimmed[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            };
            if let Some(rest) = trimmed
                .match_indices(op)
                .find(|&(pos, _)| at_word_start(pos))
                .map(|(pos, _)| &trimmed[pos + op.len()..])
                && let Some(end) = rest.find('"')
            {
                let name = &rest[..end];
                if is_erlang_module_name(name) {
                    result.push(name.to_string());
                }
            }
        }
        if (trimmed.starts_with("(\"") || trimmed.starts_with("| (\""))
            && let Some(m) = extract_first_string_literal(trimmed)
            && is_erlang_module_name(&m)
            && matches!(
                m.as_str(),
                "dreamvm_user_io"
                    | "dreamvm_on_load_coordinator"
                    | "dreamvm_internal"
                    | "dreamvm"
                    | "dreamvm_native"
                    | "dreamvm_test"
                    | "init"
                    | "net_kernel"
                    | "io"
                    | "prim_tty"
                    | "code"
                    | "code_server"
                    | "erl_prim_loader"
                    | "file"
                    | "prim_file"
                    | "records"
                    | "os_mon"
                    | "application_controller"
                    | "release_handler"
                    | "heart"
                    | "standard_error"
                    | "inet_gethost_native"
                    | "gen_tcp"
                    | "gen_udp"
                    | "gen_sctp"
                    | "inet"
                    | "inet_udp"
                    | "prim_inet"
                    | "prim_socket"
                    | "prim_net"
                    | "erl_debugger"
                    | "erts_debug"
            )
        {
            result.push(m);
        }
    }
    result.sort();
    result.dedup();
    result
}

fn is_bif_registry_or_entry_start(line: &str) -> bool {
    if line.contains("CoreBifRegistration") && line.contains('{') {
        return true;
    }
    let Some(static_pos) = line.find("static ") else {
        return false;
    };
    let declaration = &line[static_pos + "static ".len()..];
    let Some(colon_pos) = declaration.find(':') else {
        return false;
    };
    let ident = &declaration[..colon_pos];
    ident.contains("BIF_REGISTRY") || ident.contains("BIF_TABLE") || ident.contains("BIFS")
}

fn delimiter_delta(line: &str) -> i32 {
    line.chars().fold(0, |depth, ch| match ch {
        '(' | '[' | '{' => depth + 1,
        ')' | ']' | '}' => depth - 1,
        _ => depth,
    })
}

fn extract_first_string_literal(s: &str) -> Option<String> {
    let start = s.find('"')? + 1;
    let rest = &s[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_module_from_default_declaration(block: &str) -> Option<String> {
    let (path, arguments) = block.split_once('!')?;
    if !path.trim().split("::").all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    }) {
        return None;
    }
    let argument = arguments.trim().strip_prefix('(')?.trim_start();
    let literal = argument.strip_prefix('"')?;
    let (module, suffix) = literal.split_once('"')?;
    let suffix = suffix
        .trim()
        .strip_prefix(',')
        .unwrap_or(suffix.trim())
        .trim();
    (suffix == ");").then(|| module.to_owned())
}

fn extract_module_from_register_bif(block: &str) -> Option<String> {
    let (_, arguments) = block.split_once('!')?;
    let inner = arguments
        .trim()
        .strip_prefix('(')?
        .strip_suffix(");")?
        .trim();
    let mut parts = inner.split(',');
    let _entry = parts.next()?;
    let _impl_fn = parts.next()?;
    let mod_arg = parts.next()?.trim();
    let literal = mod_arg.strip_prefix('"')?.strip_suffix('"')?;
    Some(literal.to_owned())
}

fn extract_module_from_bif_attr(block: &str) -> Option<String> {
    let needle = "module = \"";
    let start = block.find(needle)? + needle.len();
    let rest = &block[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_module_from_struct_field(line: &str) -> Option<String> {
    let needle = "module:";
    let start = line.find(needle)? + needle.len();
    let rest = line[start..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn check_missing_matrix_rows(
    impl_modules: &HashSet<String>,
    matrix_modules: &HashMap<String, MatrixRow>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let mut missing: Vec<&str> = impl_modules
        .iter()
        .map(String::as_str)
        .filter(|m| !INTERNAL_MODULES.contains(m) && !matrix_modules.contains_key(*m))
        .collect();
    missing.sort_unstable();
    for m in missing {
        findings.push(format!(
            "{matrix_rel_path}:1: MISSING -- module `{m}` has native implementation \
             (BIF/exec/host) but no row in beam-compat-matrix.md"
        ));
    }
}

fn check_stale_matrix_rows(
    matrix_modules: &HashMap<String, MatrixRow>,
    impl_modules: &HashSet<String>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let mut rows: Vec<&MatrixRow> = matrix_modules.values().collect();
    rows.sort_by_key(|r| r.line);
    for row in rows {
        if row.status.claims_native_impl() && !impl_modules.contains(&row.module) {
            findings.push(format!(
                "{matrix_rel_path}:{}: STALE -- `{}` has status {:?} ({:?}) \
                 but no native BIF, exec intercept, or hosted child was found",
                row.line, row.module, row.raw_status, row.status
            ));
        }
    }
}

fn check_status_mismatch(
    matrix_modules: &HashMap<String, MatrixRow>,
    impl_modules: &HashSet<String>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let mut rows: Vec<&MatrixRow> = matrix_modules.values().collect();
    rows.sort_by_key(|r| r.line);
    for row in rows {
        if row.status.claims_no_native_impl() && impl_modules.contains(&row.module) {
            findings.push(format!(
                "{matrix_rel_path}:{}: MISMATCH -- `{}` is marked {:?} \
                 (no native impl) in the matrix, but native BIF/exec/host implementation exists",
                row.line, row.module, row.raw_status
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_parse_reports_untrustworthy_rows() {
        let source = "\
| Module | Status | Notes |
| --- | --- | --- |
| `lists` | faithful | a |
| `lists` | Status | dup with a header word |
| `maps` | wibble | unknown |
| `maps` | faithful | dup of an invalid first row |
| `sets` | partiality | label must match exactly |
| ` | faithful | lone backtick |
| `os` | partial/faithful | ok |
| `io` | auto-loaded (native service backend) | ok |
";
        let (rows, problems) = parse_matrix_modules(source);
        let mut names: Vec<_> = rows.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["io", "lists", "os"]);
        assert_eq!(rows["lists"].line, 3);
        let expected = [
            "4: DUPLICATE -- `lists` already has a row at line 3",
            "5: UNKNOWN STATUS",
            "6: DUPLICATE -- `maps` already has a row at line 5",
            "7: UNKNOWN STATUS",
            "8: MALFORMED",
        ];
        assert_eq!(problems.len(), expected.len(), "{problems:?}");
        for (problem, prefix) in problems.iter().zip(expected) {
            assert!(problem.starts_with(prefix), "{problem} vs {prefix}");
        }
    }

    #[test]
    fn status_vocabulary_is_explicit() {
        assert_eq!(classify_status(""), None);
        assert_eq!(classify_status("partiality"), None);
        assert_eq!(classify_status("faithful (unclosed"), None);
        assert_eq!(
            classify_status("supported (Unix)"),
            Some(MatrixStatus::HasImpl)
        );
        assert_eq!(
            classify_status("partial/stubbed"),
            Some(MatrixStatus::Stubbed)
        );
        assert_eq!(
            classify_status("auto-loaded (native socket callbacks)"),
            Some(MatrixStatus::AutoLoaded)
        );
    }

    #[test]
    fn hosted_evidence_reports_an_unreadable_core_vm() {
        let root = std::env::temp_dir().join(format!("compat-hosted-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let err = collect_hosted_modules(&root).expect_err("missing core_vm.rs must be an error");
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            err.contains("could not read") && err.contains("core_vm.rs"),
            "{err}"
        );
    }

    #[test]
    fn exec_guards_need_the_whole_variable_name() {
        let source = "if m == \"lists\" {}\nif item == \"tracer\" {}\n";
        assert_eq!(
            extract_exec_module_guards(source),
            vec!["lists".to_string()]
        );
    }

    #[test]
    fn extracts_bif_attr_default_and_core_table_modules() {
        let src = r#"
dreamvm::bif::bif_module!("dreamvm_liveview");

#[dreamvm_bif_macro::bif(module = "math", name = "sin", arity = 1)]
fn bif_sin() {}

pub static CORE_BIF_TABLE: &[CoreBifEntry] = &[
    CoreBifEntry {
        module: "erlang",
        name: "hd",
        arity: 1,
        func: cbif_hd,
    },
];

inventory::submit! {
    CoreBifRegistration {
        module: "persistent_term",
        function: "get",
        arity: 1,
    }
}
"#;
        let mods = extract_bif_modules_from_source(src);
        assert_eq!(
            mods,
            vec![
                "dreamvm_liveview".to_string(),
                "erlang".to_string(),
                "math".to_string(),
                "persistent_term".to_string(),
            ]
        );
    }
}
