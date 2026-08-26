//! Source boundary for observation-only local-fun OldIndex metadata.

use std::fs;
use std::path::{Path, PathBuf};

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

fn production_prefix(source: &str) -> &str {
    for (offset, _) in source.match_indices("#[cfg(test)]") {
        let after_attribute = &source[offset + "#[cfg(test)]".len()..];
        if after_attribute.trim_start().starts_with("mod ") {
            return &source[..offset];
        }
    }
    source
}

fn receiver_lines(source: &str) -> Vec<&str> {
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
        .collect()
}

#[test]
fn old_index_stays_observational_and_out_of_dispatch_identity() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest.parent().and_then(Path::parent).expect("workspace");
    let term_path = manifest.join("src/term.rs");
    let term = fs::read_to_string(&term_path).expect("term source");
    let portable =
        fs::read_to_string(manifest.join("src/portable_hash.rs")).expect("portable hash source");
    let interp_path = workspace.join("crates/dreamvm-interp/src/lib.rs");
    let interp = fs::read_to_string(&interp_path).expect("interpreter source");
    let ir = fs::read_to_string(workspace.join("crates/dreamvm-ir/src/lib.rs")).expect("IR source");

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
        .and_then(|tail| tail.split("/// Validate and prepare").next())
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

    let expected_receivers: &[(&str, &[&str])] = &[
        (
            "crates/dreamvm-bif-erlang/src/stdlib.rs",
            &[
                "closure.old_index,",
                "Term::int(i64::from(closure.old_index))",
            ],
        ),
        ("crates/dreamvm-etf/src/codec.rs", &[]),
        (
            "crates/dreamvm-etf/src/conv.rs",
            &[
                "old_index: fun.old_index,",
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
            "crates/dreamvm-interp/src/lib.rs",
            &["old_index: resolution.old_index,", "&args.old_index,"],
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
                "old_index: descriptor.old_index,",
                "old_index: source_descriptor.old_index,",
                "old_index: fun.old_index,",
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
    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let source_root = entry.expect("crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    assert_eq!(
        resolver.matches(".resolve_wire_lambda(").count(),
        1,
        "wire normalization remains the sole interpreter resolver consumer"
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
            let source = fs::read_to_string(&source_path).expect("authority source");
            assert!(
                !source.contains(".resolve_wire_lambda("),
                "local-fun resolver escaped into {}",
                source_path.display()
            );
        }
    }
    for source_path in &sources {
        let source = fs::read_to_string(source_path).expect("Rust source");
        let production = production_prefix(&source);
        assert!(
            !production.contains("resolve_lambda(") && !production.contains("lambda_index"),
            "removed MakeFun scan resolver returned at {}",
            source_path.display()
        );
    }
    let resolver_consumers = sources
        .iter()
        .filter_map(|source_path| {
            let source = fs::read_to_string(source_path).expect("Rust source");
            let count = if source_path == &interp_path {
                resolver.matches(".resolve_wire_lambda(").count()
            } else {
                production_prefix(&source)
                    .matches(".resolve_wire_lambda(")
                    .count()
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
        .collect::<Vec<_>>();
    assert_eq!(
        resolver_consumers,
        vec![("crates/dreamvm-interp/src/lib.rs".to_owned(), 1)],
        "wire resolver must have one production consumer"
    );
    for crate_name in ["dreamvm-code-server", "dreamvm-sched"] {
        let source_root = workspace.join("crates").join(crate_name).join("src");
        let mut authority_sources = Vec::new();
        rust_sources(&source_root, &mut authority_sources);
        for source_path in authority_sources {
            let source = fs::read_to_string(&source_path).expect("authority source");
            assert!(
                !production_prefix(&source).contains(".local_funs"),
                "complete FunT metadata escaped into authority at {}",
                source_path.display()
            );
        }
    }
    for source_path in &sources {
        let source = fs::read_to_string(source_path).expect("Rust source");
        let relative = source_path
            .strip_prefix(workspace)
            .expect("workspace-relative source")
            .to_string_lossy();
        let receivers = if relative == "crates/dreamvm-interp/src/lib.rs" {
            receiver_lines(&source)
        } else {
            receiver_lines(production_prefix(&source))
        };
        let expected = expected_receivers
            .iter()
            .find_map(|(path, lines)| (*path == relative).then_some(*lines))
            .unwrap_or_default();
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
            let source = fs::read_to_string(&source_path).expect("authority source");
            assert!(
                receiver_lines(production_prefix(&source)).is_empty(),
                "OldIndex escaped into production authority at {}",
                source_path.display()
            );
        }
    }

    assert!(term.contains("write!(f, \".{}.{}>\", closure.old_index, closure.old_uniq)"));
    assert!(ir.contains("pub old_index: i32"));
}
