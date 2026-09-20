//! Source boundary for observation-only local-fun OldIndex metadata.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

fn receiver_lines(source: &str) -> Vec<String> {
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .filter(|line| {
            line.match_indices(".old_index").any(|(offset, receiver)| {
                let before_is_dot = offset > 0 && line.as_bytes()[offset - 1] == b'.';
                let after = offset + receiver.len();
                let continues_identifier = line
                    .as_bytes()
                    .get(after)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
                !before_is_dot && !continues_identifier
            })
        })
        .map(str::to_owned)
        .collect()
}

fn masked_expected_receivers(expected: &[&str]) -> Vec<String> {
    expected
        .iter()
        .map(|line| rust_source::code(line).trim().to_owned())
        .collect()
}

#[test]
fn old_index_stays_observational_and_out_of_dispatch_identity() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest.parent().and_then(Path::parent).expect("workspace");
    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let source_root = entry.expect("crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    let source_views = sources
        .iter()
        .map(|path| {
            (
                path.clone(),
                rust_source::ProfiledSource::new(
                    fs::read_to_string(path).expect("workspace Rust source"),
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();

    let term_path = manifest.join("src/term.rs");
    let term = source_views.get(&term_path).expect("term source").raw();
    let portable_path = manifest.join("src/portable_hash.rs");
    let portable = source_views
        .get(&portable_path)
        .expect("portable hash source")
        .raw();
    let interp_path = workspace.join("crates/dreamvm-interp/src/lib.rs");
    let interp = source_views
        .get(&interp_path)
        .expect("interpreter source")
        .raw();
    let interp_code = rust_source::code(interp);
    let selected_native_apply_path = workspace.join("crates/dreamvm-sched/src/run_loop/drain.rs");
    let selected_native_apply = source_views
        .get(&selected_native_apply_path)
        .expect("selected native apply source")
        .raw();
    let ir_path = workspace.join("crates/dreamvm-ir/src/lib.rs");
    let ir = source_views.get(&ir_path).expect("IR source").raw();

    let closure_equality = term
        .split("impl PartialEq for FunClosure")
        .nth(1)
        .and_then(|tail| tail.split("impl FunClosure").next())
        .expect("FunClosure PartialEq body");
    assert!(!closure_equality.contains("old_index"));
    assert!(closure_equality.contains("self.index == other.index"));

    let comparison = term
        .split("fn compare_terms_iterative(")
        .nth(1)
        .and_then(|tail| tail.split("fn schedule_map_comparison").next())
        .expect("iterative term comparison body");
    assert!(!comparison.contains("old_index"));
    assert!(comparison.contains("a.index.cmp(&b.index)"));

    let strict_equality = term
        .split("impl PartialEq for Term")
        .nth(1)
        .and_then(|tail| tail.split("impl Eq for Term").next())
        .expect("Term exact-equality body");
    assert!(!strict_equality.contains("old_index"));
    assert!(strict_equality.contains("a.index == b.index"));

    let direct_hash = term
        .split("impl Hash for Term")
        .nth(1)
        .and_then(|tail| tail.split("enum HashTask").next())
        .expect("Term direct hash body");
    assert!(!direct_hash.contains("old_index"));
    assert!(direct_hash.contains("c.index.hash(state)"));
    let iterative_hash = term
        .split("fn hash_term_iterative")
        .nth(1)
        .and_then(|tail| tail.split("#[cfg(test)]").next())
        .expect("Term iterative hash body");
    assert!(!iterative_hash.contains("old_index"));
    assert!(iterative_hash.contains("fun.index.hash(state)"));
    assert!(!portable.contains("old_index"));
    assert!(portable.contains("index: fun.index"));

    let resolver = interp
        .split("pub fn resolve_wire_decoded_local_fun")
        .nth(1)
        .and_then(|tail| tail.split("/// Which callable generation").next())
        .expect("wire-decoded local-fun resolver");
    assert!(resolver.contains("resolve_wire_lambda(closure.index, closure.arity, *uniq)"));
    let query = resolver
        .split("let Some(resolution)")
        .nth(1)
        .and_then(|tail| tail.split("Cow::Owned").next())
        .expect("wire resolver query");
    assert!(!query.contains("closure.old_index"));
    assert!(!query.contains("closure.old_uniq"));
    assert_eq!(
        resolver.matches("old_index: resolution.old_index").count(),
        1
    );
    assert_eq!(resolver.matches("old_uniq: resolution.old_uniq").count(), 1);

    let selected_resolver = rust_source::item(interp, "fn resolve_selected_wire_local_fun(");
    assert!(
        selected_resolver.contains("resolve_wire_lambda(metadata.index, metadata.arity, *digest)")
    );
    assert!(!selected_resolver.contains("metadata.old_index"));
    assert!(!selected_resolver.contains("metadata.old_uniq"));

    let selected_native_apply_resolver = rust_source::item(
        selected_native_apply,
        "fn continue_selected_native_apply_fun(",
    );
    assert_eq!(
        selected_native_apply_resolver
            .matches(".resolve_wire_lambda(")
            .count(),
        1
    );
    assert!(
        selected_native_apply_resolver.contains(".resolve_wire_lambda(index, arity, new_uniq)")
    );
    assert!(!selected_native_apply_resolver.contains("old_index"));
    assert!(!selected_native_apply_resolver.contains("old_uniq"));

    let expected_receivers: &[(&str, &[&str])] = &[
        (
            "crates/dreamvm-bif-erlang/src/stdlib.rs",
            &[
                "closure.old_index,",
                "Term::int(i64::from(closure.old_index))",
            ],
        ),
        (
            "crates/dreamvm-bif-erlang/src/term_to_binary.rs",
            &["old_index: fun.old_index,"],
        ),
        (
            "crates/dreamvm-bif-traits/src/nif_load_term.rs",
            &["old_index: header.old_index,"],
        ),
        (
            "crates/dreamvm-code-server/src/activated_module.rs",
            &["old_index: fun.old_index,"],
        ),
        ("crates/dreamvm-etf/src/codec.rs", &[]),
        (
            "crates/dreamvm-etf/src/conv.rs",
            &[
                "old_index: fun.old_index,",
                "old_index: header.old_index,",
                "old_index: self.old_index,",
                "old_index: fun.old_index,",
                "old_index: fun.old_index,",
            ],
        ),
        (
            "crates/dreamvm-etf/src/decode.rs",
            &["old_index: metadata.old_index,"],
        ),
        (
            "crates/dreamvm-etf/src/encode.rs",
            &["self.write_integer_field(closure.old_index);"],
        ),
        (
            "crates/dreamvm-etf/src/selected_decode.rs",
            &["old_index: fun.old_index,"],
        ),
        (
            "crates/dreamvm-etf/src/selected_encode.rs",
            &[
                ".and_then(|len| len.checked_add(integer_field_len(header.old_index)))",
                "write_integer_field(header.old_index, &mut out);",
            ],
        ),
        (
            "crates/dreamvm-interp/src/lib.rs",
            &[
                "answer.old_index,",
                "old_index: metadata.old_index(),",
                "old_index: resolution.old_index,",
                "&args.old_index,",
            ],
        ),
        (
            "crates/dreamvm-code-server/src/registry.rs",
            &["fun.old_index,"],
        ),
        (
            "crates/dreamvm-ir/src/lib.rs",
            &["old_index: first.old_index,"],
        ),
        (
            "crates/dreamvm-ir/src/lower.rs",
            &[
                "i32::try_from(lambda.old_index)",
                "if lambda.old_index != ordinal_u32 {",
                "old_index: i32::try_from(lambda.old_index)",
                "old_index: declaration.old_index,",
                "let source_ordinal = usize::try_from(lambda.old_index)",
                "old_index: first.old_index,",
                "let ordinal = usize::try_from(lambda.old_index)",
            ],
        ),
        (
            "crates/dreamvm-ir/src/relocatable.rs",
            &[
                "if row.old_index",
                "|| args.old_index != first.old_index",
                "let ordinal = usize::try_from(fun.old_index).map_err(|_| {",
                "|| fun.old_index != row.old_index",
                "self.i32(local_fun.old_index);",
                "self.i32(row.old_index);",
                "self.i32(args.old_index);",
                "|| args.old_index != first.old_index",
            ],
        ),
        (
            "crates/dreamvm-nif/src/selected.rs",
            &["header.old_index,", "old_index: header.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/execution_word/owned_term_visit.rs",
            &["old_index: fun.old_index,", "old_index: fun.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/execution_word/region_set/storage/fragment_copy.rs",
            &["old_index: projection.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs",
            &["fun.old_index,", "fun.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/execution_word/region_set/storage.rs",
            &[
                "|| self.old_index != 0",
                "self.old_index",
                "old_index: descriptor.old_index,",
                "old_index: descriptor.old_index,",
                "old_index: source_descriptor.old_index,",
                "old_index: fun.old_index,",
                "u64::from(descriptor.old_index as u32),",
            ],
        ),
        (
            "crates/dreamvm-term/src/execution_word/structural_fragment.rs",
            &["old_index: shape.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/tagged.rs",
            &["old_index: source_fun.old_index,"],
        ),
        (
            "crates/dreamvm-term/src/term.rs",
            &["write!(f, \".{}.{}>\", closure.old_index, closure.old_uniq)?;"],
        ),
    ];
    assert_eq!(
        interp_code.matches(".resolve_wire_lambda(").count(),
        2,
        "default and selected wire normalization remain the only interpreter resolver consumers"
    );
    for crate_name in [
        "dreamvm",
        "dreamvm-code-server-cluster",
        "dreamvm-host-runtime",
        "dreamvm-jit-cranelift",
        "dreamvm-native",
        "dreamvm-native-statepoint",
        "dreamvm-node",
        "dreamvm-node-substrate",
        "dreamvm-process",
        "dreamvm-rust-process",
        "dreamvm-sched",
    ] {
        let source_root = workspace.join("crates").join(crate_name).join("src");
        assert!(
            source_root.is_dir(),
            "missing authority source root {crate_name}"
        );
        let mut authority_sources = Vec::new();
        rust_sources(&source_root, &mut authority_sources);
        for source_path in authority_sources {
            let source = source_views
                .get(&source_path)
                .expect("cached authority source");
            let expected = usize::from(source_path == selected_native_apply_path);
            assert_eq!(
                source
                    .production_if_any(&[".resolve_wire_lambda("])
                    .map_or(0, |production| production
                        .matches(".resolve_wire_lambda(")
                        .count()),
                expected,
                "unexpected local-fun resolver census in {}",
                source_path.display()
            );
        }
    }
    for source_path in &sources {
        let source = source_views.get(source_path).expect("cached Rust source");
        if let Some(production) = source.production_if_any(&["resolve_lambda(", "lambda_index"]) {
            assert!(
                !production.contains("resolve_lambda(") && !production.contains("lambda_index"),
                "removed MakeFun scan resolver returned at {}",
                source_path.display()
            );
        }
    }
    let resolver_consumers = sources
        .iter()
        .filter_map(|source_path| {
            let count = if source_path == &interp_path {
                interp_code.matches(".resolve_wire_lambda(").count()
            } else {
                source_views
                    .get(source_path)
                    .expect("cached Rust source")
                    .production_if_any(&[".resolve_wire_lambda("])
                    .map_or(0, |production| {
                        production.matches(".resolve_wire_lambda(").count()
                    })
            };
            (count != 0).then(|| {
                (
                    source_path
                        .strip_prefix(workspace)
                        .expect("workspace-relative resolver source")
                        .to_string_lossy()
                        .into_owned(),
                    count,
                )
            })
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        resolver_consumers,
        BTreeMap::from([
            ("crates/dreamvm-interp/src/lib.rs".to_owned(), 2),
            ("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1,),
        ]),
        "wire resolvers must remain at their exact interpreter and selected native-apply owners"
    );
    for crate_name in ["dreamvm-code-server", "dreamvm-sched"] {
        let source_root = workspace.join("crates").join(crate_name).join("src");
        let mut authority_sources = Vec::new();
        rust_sources(&source_root, &mut authority_sources);
        for source_path in authority_sources {
            let source = source_views
                .get(&source_path)
                .expect("cached authority source");
            if let Some(production) = source.production_if_any(&[".local_funs"]) {
                assert!(
                    !production.contains(".local_funs"),
                    "complete FunT metadata escaped into authority at {}",
                    source_path.display()
                );
            }
        }
    }
    for source_path in &sources {
        let relative = source_path
            .strip_prefix(workspace)
            .expect("workspace-relative source")
            .to_string_lossy();
        let receivers = source_views
            .get(source_path)
            .expect("cached Rust source")
            .production_if_any(&[".old_index"])
            .map(receiver_lines)
            .unwrap_or_default();
        let expected = expected_receivers
            .iter()
            .find_map(|(path, lines)| (*path == relative).then_some(*lines))
            .unwrap_or_default();
        let expected = masked_expected_receivers(expected);
        assert_eq!(
            receivers, expected,
            "unexpected OldIndex receiver in {relative}"
        );
    }

    for crate_name in [
        "dreamvm",
        "dreamvm-code-server-cluster",
        "dreamvm-gc",
        "dreamvm-host-runtime",
        "dreamvm-jit-cranelift",
        "dreamvm-messaging",
        "dreamvm-native",
        "dreamvm-node",
        "dreamvm-node-substrate",
        "dreamvm-process",
        "dreamvm-rust-process",
        "dreamvm-sched",
    ] {
        let source_root = workspace.join("crates").join(crate_name).join("src");
        if !source_root.is_dir() {
            continue;
        }
        let mut authority_sources = Vec::new();
        rust_sources(&source_root, &mut authority_sources);
        for source_path in authority_sources {
            let relative = source_path
                .strip_prefix(workspace)
                .expect("workspace-relative authority source")
                .to_string_lossy();
            let expected = if source_path == interp_path {
                &[][..]
            } else {
                expected_receivers
                    .iter()
                    .find_map(|(path, lines)| (*path == relative).then_some(*lines))
                    .unwrap_or_default()
            };
            assert_eq!(
                source_views
                    .get(&source_path)
                    .expect("cached authority source")
                    .production_if_any(&[".old_index"])
                    .map(receiver_lines)
                    .unwrap_or_default(),
                masked_expected_receivers(expected),
                "OldIndex escaped its exact observational metadata boundary at {}",
                source_path.display()
            );
        }
    }

    assert!(term.contains("write!(f, \".{}.{}>\", closure.old_index, closure.old_uniq)"));
    assert!(ir.contains("pub old_index: i32"));
}
