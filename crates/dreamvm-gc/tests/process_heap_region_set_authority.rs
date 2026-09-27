//! Production authority boundary for the Slice 5b heap cutover.

use std::collections::BTreeMap;
use std::fs;
#[cfg(feature = "term-heap-kernel-migration")]
use std::num::NonZeroU64;
use std::path::Path;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::{INITIAL_HEAP_SIZE, ProcessHeap, ProcessRegionPostCollection, Rootset};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::external_manifest::ExternalManifestVmOwner;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection, AtomIndex, ExecutionWord,
    FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentVmDomain,
    FragmentVmOwner, ModuleLiteralActivationIdentity, ModuleLiteralInput,
    ModuleLiteralValueBatchPreparationRejection, ObjectKind, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedTerm, OwnedTermCohort, OwnedTermCohortRejection, OwnedTermImportBatchPreparationRejection,
    OwnedTermInstallPreparationRejection, PreparedModuleLiteralValueBatch, PreparedTermBuildPlan,
    RegionSetCollectionKind, RegionSetFragmentInstallRejection, SchedulerTermLease,
    SealedUniqueFragment, SegmentId, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
    WordCount, WordOffset, atom_registry, execution_word_proof,
};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_etf::Term as EtfTerm;

#[cfg(feature = "term-heap-kernel-migration")]
fn activation(generation: u64) -> ModuleLiteralActivationIdentity {
    ModuleLiteralActivationIdentity::new(
        NonZeroU64::new(1).unwrap(),
        NonZeroU64::new(generation).unwrap(),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_literal_roles(
    cohort: &ActivatedModuleLiteralCohort,
    roles: &[usize],
    lease: &SchedulerTermLease,
) -> PreparedModuleLiteralValueBatch {
    let selections = roles
        .iter()
        .map(|role| {
            cohort
                .roles()
                .get(*role)
                .and_then(|role| cohort.select_role(role))
                .expect("dense role belongs to its exact activation")
        })
        .collect();
    ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        selections, lease,
    )
    .unwrap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn sealed_two_root_fragment(domain: &FragmentVmDomain) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_local(
            dreamvm_term::FragmentReferenceKind::Cons,
            segment,
            WordOffset::new(2).unwrap(),
        ),
        proof.fragment_small(29).unwrap(),
        proof.fragment_nil(),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(4).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Cons),
        ],
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Cons,
            segment,
            WordOffset::new(2).unwrap(),
        ),
    ];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn sealed_io_reply_fragment(
    domain: &FragmentVmDomain,
    io_reply: &AtomIndex,
) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
        proof.fragment_atom(io_reply.index()).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(4).unwrap(),
        ),
        proof.fragment_local(
            FragmentReferenceKind::Cons,
            segment,
            WordOffset::new(8).unwrap(),
        ),
        proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
        proof.fragment_bigint_limb(11),
        proof.fragment_bigint_limb(13),
        proof.fragment_bigint_limb(17),
        proof.fragment_small(29).unwrap(),
        proof.fragment_nil(),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(words.len() as u64).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Ref),
            proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::Cons),
        ],
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Cons,
            segment,
            WordOffset::new(8).unwrap(),
        ),
    ];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn sealed_inline_io_reply_fragment(
    domain: &FragmentVmDomain,
    io_reply: &AtomIndex,
    reply: &AtomIndex,
) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
        proof.fragment_atom(io_reply.index()).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(4).unwrap(),
        ),
        proof.fragment_atom(reply.index()).unwrap(),
        proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
        proof.fragment_bigint_limb(19),
        proof.fragment_bigint_limb(23),
        proof.fragment_bigint_limb(29),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(words.len() as u64).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Ref),
        ],
    );
    let roots = vec![proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(0).unwrap(),
    )];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn binary_term_build_plan(bytes: Vec<u8>) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
        builder.select_result(binary)
    })
    .unwrap()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn install_resident_binary(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    bytes: Vec<u8>,
) -> ExecutionWord {
    let plan = binary_term_build_plan(bytes);
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

#[test]
fn process_heap_owns_the_only_execution_word_region_set() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let heap = fs::read_to_string(manifest.join("src/heap.rs")).expect("ProcessHeap source");
    let process_heap = heap
        .split_once("pub struct ProcessHeap {")
        .and_then(|(_, body)| body.split_once("\n}"))
        .map(|(body, _)| body)
        .expect("ProcessHeap body");

    assert_eq!(
        process_heap.matches("region_set: RegionSetOwner,").count(),
        1,
        "ProcessHeap must own exactly one execution-word RegionSet"
    );
    for replaced_authority in ["young: Vec<Term>", "old: Vec<Term>", "migration_authority:"] {
        assert!(
            !process_heap.contains(&format!(
                "#[cfg(feature = \"term-heap-kernel-migration\")]\n    {replaced_authority}"
            )),
            "the Slice 5b composition must not select replaced heap authority `{replaced_authority}`"
        );
    }
}

fn rust_source_token_census(root: &Path, token: &str) -> BTreeMap<String, usize> {
    fn visit(root: &Path, path: &Path, token: &str, census: &mut BTreeMap<String, usize>) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("Rust source directory") {
                visit(
                    root,
                    &entry.expect("Rust source entry").path(),
                    token,
                    census,
                );
            }
            return;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            return;
        }
        let source = fs::read_to_string(path).expect("Rust source");
        let count = source.matches(token).count();
        if count != 0 {
            census.insert(
                path.strip_prefix(root)
                    .expect("source beneath workspace")
                    .to_string_lossy()
                    .replace('\\', "/"),
                count,
            );
        }
    }

    let mut census = BTreeMap::new();
    visit(root, &root.join("crates"), token, &mut census);
    census
}

fn production_rust_source_token_census(root: &Path, token: &str) -> BTreeMap<String, usize> {
    fn visit(root: &Path, path: &Path, token: &str, census: &mut BTreeMap<String, usize>) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("Rust source directory") {
                visit(
                    root,
                    &entry.expect("Rust source entry").path(),
                    token,
                    census,
                );
            }
            return;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            return;
        }
        let source = fs::read_to_string(path).expect("Rust source");
        let count = source.matches(token).count();
        if count != 0 {
            census.insert(
                path.strip_prefix(root)
                    .expect("source beneath workspace")
                    .to_string_lossy()
                    .replace('\\', "/"),
                count,
            );
        }
    }

    let mut census = BTreeMap::new();
    for entry in fs::read_dir(root.join("crates")).expect("workspace crates directory") {
        let source_root = entry.expect("workspace crate entry").path().join("src");
        if source_root.is_dir() {
            visit(root, &source_root, token, &mut census);
        }
    }
    census
}

fn rust_lexical_code(source: &str) -> String {
    fn char_literal_end(source: &str, quote: usize) -> Option<usize> {
        let bytes = source.as_bytes();
        let content = quote + 1;
        let closing = if bytes.get(content) == Some(&b'\\') {
            match bytes.get(content + 1) {
                Some(b'x') => content + 4,
                Some(b'u') if bytes.get(content + 2) == Some(&b'{') => source[content + 3..]
                    .find('}')
                    .map(|offset| content + 4 + offset)?,
                Some(_) => content + 2,
                None => return None,
            }
        } else {
            content + source[content..].chars().next()?.len_utf8()
        };
        (bytes.get(closing) == Some(&b'\'')).then_some(closing + 1)
    }

    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let mut index = 0usize;
    while index < bytes.len() {
        let next = bytes.get(index + 1).copied();
        if bytes[index] == b'/' && next == Some(b'/') {
            let end = source[index..]
                .find('\n')
                .map_or(bytes.len(), |offset| index + offset);
            code[index..end].fill(b' ');
            index = end;
            continue;
        }
        if bytes[index] == b'/' && next == Some(b'*') {
            let start = index;
            let mut depth = 1usize;
            index += 2;
            while index < bytes.len() && depth != 0 {
                let next = bytes.get(index + 1).copied();
                if bytes[index] == b'/' && next == Some(b'*') {
                    depth += 1;
                    index += 2;
                } else if bytes[index] == b'*' && next == Some(b'/') {
                    depth = depth
                        .checked_sub(1)
                        .expect("block-comment depth remains balanced");
                    index += 2;
                } else {
                    index += 1;
                }
            }
            code[start..index].fill(b' ');
            continue;
        }

        let raw_prefix_len = match (bytes[index], next) {
            (b'r', _) => Some(1usize),
            (b'b' | b'c', Some(b'r')) => Some(2usize),
            _ => None,
        };
        if let Some(prefix_len) = raw_prefix_len {
            let prefix_end = index + prefix_len;
            let mut quote = prefix_end;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                let hashes = quote - prefix_end;
                let terminator = format!("\"{}", "#".repeat(hashes));
                let end = source[quote + 1..]
                    .find(&terminator)
                    .map_or(bytes.len(), |offset| quote + 1 + offset + terminator.len());
                code[index..end].fill(b' ');
                index = end;
                continue;
            }
        }
        if bytes[index] == b'"' {
            let start = index;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            code[start..index].fill(b' ');
            continue;
        }
        if bytes[index] == b'\''
            && let Some(end) = char_literal_end(source, index)
        {
            code[index..end].fill(b' ');
            index = end;
            continue;
        }
        index += 1;
    }
    String::from_utf8(code).expect("lexical Rust source remains UTF-8")
}

fn without_test_items(source: &str) -> String {
    fn starts_item(source: &str, cursor: usize) -> bool {
        let line = source[cursor..]
            .split_once('\n')
            .map_or(&source[cursor..], |(line, _)| line)
            .trim_start();
        let line = if let Some(public) = line.strip_prefix("pub(") {
            public
                .split_once(')')
                .map(|(_, item)| item.trim_start())
                .unwrap_or("")
        } else {
            line.strip_prefix("pub ").unwrap_or(line)
        };
        let line = ["unsafe ", "async ", "default "]
            .into_iter()
            .fold(line, |line, prefix| {
                line.strip_prefix(prefix).unwrap_or(line)
            });
        [
            "const ",
            "enum ",
            "extern ",
            "fn ",
            "impl ",
            "impl<",
            "macro ",
            "macro_rules!",
            "mod ",
            "static ",
            "struct ",
            "trait ",
            "type ",
            "union ",
            "use ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    }

    let mut production = source.as_bytes().to_vec();
    let mut search = 0usize;
    while let Some(relative) = source[search..].find("#[") {
        let attribute_start = search + relative;
        let mut bracket_depth = 0usize;
        let mut attribute_end = None;
        for (offset, byte) in source.as_bytes()[attribute_start..].iter().enumerate() {
            match byte {
                b'[' => bracket_depth += 1,
                b']' => {
                    bracket_depth = bracket_depth
                        .checked_sub(1)
                        .expect("Rust attribute bracket depth remains balanced");
                    if bracket_depth == 0 {
                        attribute_end = Some(attribute_start + offset + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let attribute_end = attribute_end.expect("balanced Rust attribute");
        let attribute: String = source[attribute_start..attribute_end]
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let selects_tests = attribute == "#[cfg(test)]"
            || attribute
                .strip_prefix("#[cfg(all(")
                .and_then(|attribute| attribute.strip_suffix("))]"))
                .is_some_and(|attribute| attribute.split(',').any(|predicate| predicate == "test"));
        if !selects_tests {
            search = attribute_end;
            continue;
        }

        let mut cursor = attribute_end;
        loop {
            cursor += source.as_bytes()[cursor..]
                .iter()
                .take_while(|byte| byte.is_ascii_whitespace())
                .count();
            if !source[cursor..].starts_with("#[") {
                break;
            }
            let mut depth = 0usize;
            for byte in &source.as_bytes()[cursor..] {
                cursor += 1;
                match byte {
                    b'[' => depth += 1,
                    b']' => {
                        depth = depth
                            .checked_sub(1)
                            .expect("adjacent Rust attribute remains balanced");
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        if !starts_item(source, cursor) {
            let mut paren_depth = 0usize;
            let mut bracket_depth = 0usize;
            let mut node_end = None;
            let mut body_start = None;
            for (offset, byte) in source.as_bytes()[cursor..].iter().enumerate() {
                match byte {
                    b'(' => paren_depth += 1,
                    b')' => {
                        paren_depth = paren_depth
                            .checked_sub(1)
                            .expect("test-only Rust node has balanced parentheses")
                    }
                    b'[' => bracket_depth += 1,
                    b']' => {
                        bracket_depth = bracket_depth
                            .checked_sub(1)
                            .expect("test-only Rust node has balanced brackets")
                    }
                    b'{' if paren_depth == 0 && bracket_depth == 0 => {
                        body_start = Some(cursor + offset);
                        break;
                    }
                    b',' | b';' if paren_depth == 0 && bracket_depth == 0 => {
                        node_end = Some(cursor + offset + 1);
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(body_start) = body_start {
                let mut depth = 0usize;
                for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
                    match byte {
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth
                                .checked_sub(1)
                                .expect("test-only Rust node has balanced braces");
                            if depth == 0 {
                                node_end = Some(body_start + offset + 1);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let node_end = node_end.expect("bounded cfg(test) Rust node");
            production[attribute_start..node_end].fill(b' ');
            search = node_end;
            continue;
        }

        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut item_end = None;
        let mut body_start = None;
        for (offset, byte) in source.as_bytes()[cursor..].iter().enumerate() {
            match byte {
                b'(' => paren_depth += 1,
                b')' => {
                    paren_depth = paren_depth
                        .checked_sub(1)
                        .expect("test-only Rust item has balanced parentheses")
                }
                b'[' => bracket_depth += 1,
                b']' => {
                    bracket_depth = bracket_depth
                        .checked_sub(1)
                        .expect("test-only Rust item has balanced brackets")
                }
                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                    body_start = Some(cursor + offset);
                    break;
                }
                b';' if paren_depth == 0 && bracket_depth == 0 => {
                    item_end = Some(cursor + offset + 1);
                    break;
                }
                _ => {}
            }
        }
        if let Some(body_start) = body_start {
            let mut depth = 0usize;
            for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
                match byte {
                    b'{' => depth += 1,
                    b'}' => {
                        depth = depth
                            .checked_sub(1)
                            .expect("test-only Rust item has balanced braces");
                        if depth == 0 {
                            item_end = Some(body_start + offset + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let item_end = item_end.expect("balanced cfg(test) Rust item");
        production[attribute_start..item_end].fill(b' ');
        search = item_end;
    }
    String::from_utf8(production).expect("production Rust source remains UTF-8")
}

fn production_rust_identifier_census(root: &Path, token: &str) -> BTreeMap<String, usize> {
    fn visit(root: &Path, path: &Path, token: &str, census: &mut BTreeMap<String, usize>) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("Rust source directory") {
                visit(
                    root,
                    &entry.expect("Rust source entry").path(),
                    token,
                    census,
                );
            }
            return;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            return;
        }
        let source = fs::read_to_string(path).expect("Rust source");
        let source = without_test_items(&rust_lexical_code(&source));
        let count = source
            .match_indices(token)
            .filter(|(offset, _)| {
                *offset == 0
                    || !source.as_bytes()[offset - 1].is_ascii_alphanumeric()
                        && source.as_bytes()[offset - 1] != b'_'
            })
            .count();
        if count != 0 {
            census.insert(
                path.strip_prefix(root)
                    .expect("source beneath workspace")
                    .to_string_lossy()
                    .replace('\\', "/"),
                count,
            );
        }
    }

    let mut census = BTreeMap::new();
    for entry in fs::read_dir(root.join("crates")).expect("workspace crates directory") {
        let source_root = entry.expect("workspace crate entry").path().join("src");
        if source_root.is_dir() {
            visit(root, &source_root, token, &mut census);
        }
    }
    census
}

fn lexical_rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source.find(marker).expect("guarded Rust item");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded Rust item body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .expect("guarded Rust item has balanced braces");
                if depth == 0 {
                    return &source[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("balanced guarded Rust item")
}

fn lexical_item_has_cfg(source: &str, lexical: &str, marker: &str, expected: &str) -> bool {
    let start = lexical.find(marker).expect("guarded Rust item marker");
    let expected_lexical = rust_lexical_code(expected);
    let mut cursor = start;
    let mut found = false;
    loop {
        while cursor != 0 && source.as_bytes()[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        let line_start = source[..cursor].rfind('\n').map_or(0, |offset| offset + 1);
        let line = source[line_start..cursor].trim();
        if !line.starts_with("#[") {
            break;
        }
        found |= line == expected && lexical[line_start..cursor].trim() == expected_lexical.trim();
        if line_start == 0 {
            break;
        }
        cursor = line_start;
    }
    found
}

#[test]
fn resume_authority_census_ignores_literals_comments_and_test_items() {
    let source = r####"
        // ResumeContext::new( and impl ResumeDestination for Ghost {}
        /* ResumeContext::new( /* impl ResumeDestination for Ghost {} */ */
        const NORMAL: &str = "ResumeContext::new( impl ResumeDestination for Ghost {}";
        const BYTE: &[u8] = b"ResumeContext::new( impl ResumeDestination for Ghost {}";
        const C_STRING: &CStr = c"ResumeContext::new( impl ResumeDestination for Ghost {}";
        const RAW: &str = r#"ResumeContext::new( impl ResumeDestination for Ghost {}"#;
        const RAW_BYTE: &[u8] = br##"ResumeContext::new( "# impl ResumeDestination for Ghost {}"##;
        const RAW_C: &CStr = cr###"ResumeContext::new( "## impl ResumeDestination for Ghost {}"###;
        const CHAR: char = '{';
        const BYTE_CHAR: u8 = b'}';
        fn lifetime<'ResumeDestination>(value: &'ResumeDestination str) {}

        #[cfg(test)]
        mod tests {
            fn ghost() { ResumeContext::new(); }
            impl ResumeDestination for Ghost {}
        }

        #[cfg(all(feature = "selected", test))]
        fn selected_test() { ResumeContext::new(); }

        let _nested_initializer = Some(Fixture {
            #[cfg(test)]
            test_only_field: false,
            production_field: true,
        });

        fn production_statement() {
            #[cfg(test)]
            let test_only_value = ResumeContext::new();
            ResumeContext::new();
        }

        #[cfg(any(test, feature = "selected"))]
        fn selected_production() { ResumeContext::new(); }

        #[cfg(not(test))]
        impl ResumeDestination for Live {}
    "####;
    let lexical = rust_lexical_code(source);
    let production = without_test_items(&lexical);
    assert_eq!(production.matches("ResumeContext::new(").count(), 2);
    assert_eq!(production.matches("ResumeDestination for").count(), 1);
    let selected = lexical_rust_item(&production, "fn selected_production()");
    assert_eq!(selected.matches("ResumeContext::new(").count(), 1);
    let destination = lexical_rust_item(&production, "impl ResumeDestination for Live");
    assert_eq!(destination.matches("ResumeDestination for").count(), 1);
}

#[test]
fn activated_module_literal_authority_is_batch_only() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");

    for (token, expected, message) in [
        (
            concat!("install_prepared_same_vm_module_literal_", "batch("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    5,
                ),
            ]),
            "ProcessHeap is the sole production consumer of a prepared activated-literal batch",
        ),
        (
            concat!(
                "install_prepared_same_vm_module_literal_batch_with_",
                "fault("
            ),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                2,
            )]),
            "the activated-literal batch fault terminal stays confined to lower proofs",
        ),
        (
            concat!("install_prepared_same_vm_module_literal_batch_", "inner("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                3,
            )]),
            "the activated-literal batch transaction has one lower implementation and two bounded entry points",
        ),
        (
            concat!("pub fn prepare_same_vm_module_literal_batch_", "install"),
            BTreeMap::from([("crates/dreamvm-gc/src/heap.rs".to_owned(), 1)]),
            "the complete-inventory batch preparation capability has one definition",
        ),
        (
            concat!(".prepare_same_vm_module_literal_batch_", "install("),
            BTreeMap::from([
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 8),
            ]),
            "only the scheduler and focused complete-inventory proofs prepare activated-literal batches",
        ),
        (
            concat!(
                "pub fn prepare_same_vm_process_module_literal_batch_",
                "import"
            ),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs".to_owned(),
                1,
            )]),
            "the VM-qualified activated-literal batch preparation capability has one definition",
        ),
        (
            concat!("::prepare_same_vm_process_module_literal_batch_", "import("),
            BTreeMap::from([
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "only the interpreter and focused lower proofs qualify activated-literal batches for import",
        ),
        (
            concat!("fn into_module_literal_batch_", "parts("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs".to_owned(),
                1,
            )]),
            "the prepared activated-literal batch extractor has one private definition",
        ),
        (
            concat!(".into_module_literal_batch_", "parts()"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                4,
            )]),
            "only RegionSet batch import and focused accounting proofs extract prepared literal storage",
        ),
    ] {
        assert_eq!(
            rust_source_token_census(workspace, token),
            expected,
            "{message}"
        );
    }

    for retired in [
        concat!(".install_prepared_same_vm_module_", "literal("),
        concat!(".install_prepared_same_vm_module_literal_with_", "fault("),
        concat!(".prepare_same_vm_module_literal_", "install("),
        concat!(".prepare_same_vm_module_literal_process_", "import("),
        concat!(".into_module_literal_", "storage()"),
    ] {
        assert!(
            rust_source_token_census(workspace, retired).is_empty(),
            "the single activated-literal authority `{retired}` must stay deleted"
        );
    }

    let module_literal = fs::read_to_string(
        workspace.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"),
    )
    .expect("module-literal source");
    assert!(!module_literal.contains(concat!("pub struct ActivatedModuleLiteral", "Value {")));
    assert!(!module_literal.contains(concat!("pub struct PreparedModuleLiteral", "Value {")));
}

#[test]
fn fragment_install_capabilities_have_exact_recursive_callers() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");

    let raw =
        production_rust_source_token_census(workspace, concat!("install_fragment_root_", "batch("));
    assert_eq!(
        raw,
        BTreeMap::from([
            ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
            (
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                15,
            ),
        ]),
        "only ProcessHeap may call the raw RegionSet Fragment installer in production"
    );

    assert_eq!(
        production_rust_source_token_census(workspace, concat!("install_prepared_term_", "build("),),
        BTreeMap::from([
            ("crates/dreamvm-bif-asn1/src/lib.rs".to_owned(), 1),
            ("crates/dreamvm-bif-erlang/src/counters.rs".to_owned(), 2),
            ("crates/dreamvm-bif-traits/src/selected.rs".to_owned(), 7),
            ("crates/dreamvm-etf/src/selected_decode.rs".to_owned(), 1),
            ("crates/dreamvm-fiber/src/registry.rs".to_owned(), 1),
            ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
            (
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                27,
            ),
            (
                "crates/dreamvm-term/src/execution_word/region_set/storage/binary_match_range_evidence.rs"
                    .to_owned(),
                3,
            ),
        ]),
        "purpose-bound builders and focused lower proofs consume prepared term builds",
    );

    for (token, expected, message) in [
        (
            concat!("install_prepared_same_vm_module_literal_", "batch("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    5,
                ),
            ]),
            "ProcessHeap is the sole production consumer of a prepared activated-literal batch",
        ),
        (
            concat!(
                "install_prepared_same_vm_module_literal_batch_with_",
                "fault("
            ),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                2,
            )]),
            "the activated-literal batch fault terminal has one test-only definition",
        ),
        (
            concat!("install_prepared_same_vm_module_literal_batch_", "inner("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                3,
            )]),
            "the activated-literal batch transaction has one lower implementation and two bounded entry points",
        ),
        (
            concat!("pub fn prepare_same_vm_module_literal_batch_", "install"),
            BTreeMap::from([("crates/dreamvm-gc/src/heap.rs".to_owned(), 1)]),
            "the activated-literal batch complete-inventory preparation capability has one definition",
        ),
        (
            concat!(".prepare_same_vm_module_literal_batch_", "install("),
            BTreeMap::from([
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 8),
            ]),
            "only the scheduler and focused complete-inventory proofs prepare activated-literal batches",
        ),
        (
            concat!(
                "pub fn prepare_same_vm_process_module_literal_batch_",
                "import"
            ),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs".to_owned(),
                1,
            )]),
            "the VM-qualified activated-literal batch preparation capability has one definition",
        ),
        (
            concat!("::prepare_same_vm_process_module_literal_batch_", "import("),
            BTreeMap::from([
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "only the interpreter and focused lower proofs qualify activated-literal batches for import",
        ),
        (
            concat!("fn into_module_literal_batch_", "parts("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs".to_owned(),
                1,
            )]),
            "the prepared activated-literal batch extractor has one private definition",
        ),
        (
            concat!(".into_module_literal_batch_", "parts()"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                4,
            )]),
            "only RegionSet batch import and focused accounting proofs extract prepared literal storage",
        ),
        (
            concat!("FragmentCopyPlan::prepare_module_", "literal("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                3,
            )]),
            "the literal-specific copy planner has batch RegionSet callers plus one focused accounting proof",
        ),
        (
            concat!("prepare_module_literal_hamt_", "stores("),
            BTreeMap::from([
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage/fragment_copy.rs"
                        .to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-term/tests/fragment_heap_copy_source_guard.rs".to_owned(),
                    1,
                ),
            ]),
            "the HAMT helper has one definition, one caller, and one exact source guard",
        ),
        (
            concat!("pub fn activate_module_literal_", "image"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs".to_owned(),
                1,
            )]),
            "the term domain owns the sole activated module-image constructor",
        ),
        (
            concat!(".activate_module_literal_", "image("),
            BTreeMap::from([
                ("crates/dreamvm-code-server/src/registry.rs".to_owned(), 1),
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    6,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    35,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"
                        .to_owned(),
                    11,
                ),
            ]),
            "module-image activation remains confined to CodeServer, ProcessHeap, and focused lower proofs",
        ),
        (
            concat!("install_selected_fragment_", "root("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                2,
            )]),
            "the selected-root installer has one definition and one detached-term consumer",
        ),
        (
            concat!("install_detached_", "term("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    4,
                ),
            ]),
            "ProcessHeap owns the exported-slot and opaque built-result detached-term terminals",
        ),
        (
            concat!("install_detached_mailbox_", "cohort("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    1,
                ),
            ]),
            "ProcessHeap is the sole consumer of the whole mailbox-cohort installer",
        ),
        (
            concat!("into_detached_", "root("),
            BTreeMap::from([
                (
                    "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/term_domain.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-term/tests/rust_panic_reason_builder_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "the checked selected-root consumer has only typed storage, trap tuple, panic-reason, and focused proof callers",
        ),
        (
            concat!("into_message_root_", "batch("),
            BTreeMap::from([
                (
                    "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    1,
                ),
            ]),
            "the fixed mailbox subset has one constructor and one exact installer consumer",
        ),
        (
            concat!("detach_process_message_", "root_batch("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    3,
                ),
            ]),
            "the typed process-message classifier has one GC bridge and focused lower proofs",
        ),
        (
            concat!("install_prepared_mailbox_", "cohort("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    3,
                ),
                ("crates/dreamvm-process/src/inbox.rs".to_owned(), 1),
            ]),
            "the prepared whole-cohort publisher has one Inbox caller plus focused proofs",
        ),
        (
            concat!("pub fn prepare_term_", "build"),
            BTreeMap::from([("crates/dreamvm-gc/src/heap.rs".to_owned(), 2)]),
            "the direct and pinned builders have complete-inventory preparation capabilities",
        ),
        (
            concat!("prepare_same_vm_process_term_", "build"),
            BTreeMap::from([
                ("crates/dreamvm-bif-asn1/src/lib.rs".to_owned(), 1),
                ("crates/dreamvm-bif-erlang/src/counters.rs".to_owned(), 2),
                ("crates/dreamvm-bif-traits/src/selected.rs".to_owned(), 7),
                ("crates/dreamvm-etf/src/selected_decode.rs".to_owned(), 1),
                ("crates/dreamvm-fiber/src/registry.rs".to_owned(), 1),
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 3),
                ("crates/dreamvm-sched/src/root_inventory.rs".to_owned(), 5),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    28,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage/binary_match_range_evidence.rs"
                        .to_owned(),
                    3,
                ),
            ]),
            "semantic plans use only purpose-bound complete-inventory seams",
        ),
        (
            concat!(".prepare_term_", "build("),
            BTreeMap::from([
                (
                    "crates/dreamvm-bif-crypto/src/certificate_result.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-bif-inet/src/owned_reason_test_support.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-bif-inet/src/selected_controlling_process.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    5,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    7,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_cohort_detach.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_detach.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_term_build_transaction.rs"
                        .to_owned(),
                    4,
                ),
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
                (
                    "crates/dreamvm-messaging/src/selected_delivery.rs".to_owned(),
                    1,
                ),
                ("crates/dreamvm-nif/src/selected.rs".to_owned(), 2),
                (
                    "crates/dreamvm-node-substrate/src/native_callback.rs".to_owned(),
                    1,
                ),
                ("crates/dreamvm-process/src/resident_ops.rs".to_owned(), 2),
                (
                    "crates/dreamvm-resources/src/socket_delivery.rs".to_owned(),
                    1,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 16),
                ("crates/dreamvm-sched/src/root_inventory.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_apply_badarg_source_guard.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_call_fun_badarg_source_guard.rs"
                        .to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_exception_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "only purpose-bound selected transactions, including send/3 badopt materialization, and focused proofs consume the direct builder",
        ),
        (
            concat!("builder.", "existing("),
            BTreeMap::from([
                ("crates/dreamvm-bif-erlang/src/dreamvm_mod.rs".to_owned(), 1),
                ("crates/dreamvm-bif-erlang/src/io_format.rs".to_owned(), 1),
                ("crates/dreamvm-bif-erlang/src/process.rs".to_owned(), 4),
                ("crates/dreamvm-bif-erlang/src/stdlib.rs".to_owned(), 1),
                ("crates/dreamvm-bif-jiffy/src/selected.rs".to_owned(), 5),
                ("crates/dreamvm-bif-lists/src/construction.rs".to_owned(), 3),
                ("crates/dreamvm-bif-lists/src/search.rs".to_owned(), 1),
                ("crates/dreamvm-bif-lists/src/sequence.rs".to_owned(), 2),
                ("crates/dreamvm-bif-zstd/src/selected.rs".to_owned(), 1),
                ("crates/dreamvm-error/src/lib.rs".to_owned(), 6),
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_module_literal_transaction.rs".to_owned(),
                    5,
                ),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    4,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_term_build_transaction.rs"
                        .to_owned(),
                    2,
                ),
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 50),
                ("crates/dreamvm-nif/src/selected.rs".to_owned(), 1),
                ("crates/dreamvm-port/src/selected.rs".to_owned(), 1),
                ("crates/dreamvm-process/src/inbox.rs".to_owned(), 9),
                ("crates/dreamvm-process/src/process.rs".to_owned(), 5),
                (
                    "crates/dreamvm-process/tests/selected_send_trace_source_guard.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-resources/src/http_delivery.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-resources/src/socket_delivery.rs".to_owned(),
                    14,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 24),
                ("crates/dreamvm-sched/src/root_inventory.rs".to_owned(), 8),
                ("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 4),
                (
                    "crates/dreamvm-sched/tests/selected_runtime_debugger_send_source_guard.rs"
                        .to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_socket_framed_list_source_guard.rs"
                        .to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    23,
                ),
            ]),
            "resident builder edges, including get_state invalid replies, send badarg terms, mailbox-await returns, port payloads, authored trace targets, and focused guards, originate only from typed local-root inventories",
        ),
        (
            concat!("prepare_same_vm_process_cohort_", "install"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
                (
                    "crates/dreamvm-gc/tests/guarded_owned_term_import_batch_source_guard.rs"
                        .to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    2,
                ),
            ]),
            "owned values may be prepared only by ProcessHeap and focused term proofs",
        ),
        (
            concat!("install_prepared_same_vm_owned_", "term("),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    5,
                ),
            ]),
            "ProcessHeap is the sole production consumer of prepared owned values",
        ),
        (
            concat!("prepare_same_vm_process_", "install"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    4,
                ),
            ]),
            "owned cohorts have one term preparation and one ProcessHeap consumer",
        ),
        (
            concat!("install_prepared_same_vm_owned_term_", "cohort"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    3,
                ),
            ]),
            "ProcessHeap is the sole production consumer of an owned cohort",
        ),
        (
            concat!("let (roles, shared) = prepared.", "into_parts()"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                1,
            )]),
            "the prepared owned cohort has one exact lower extractor",
        ),
        (
            concat!("prepare_shared_owned_cohort_heap_copy_", "transit("),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                2,
            )]),
            "the shared owned cohort has one exact transit constructor and caller",
        ),
        (
            concat!("prepare_same_vm_owned_term_cohort_", "install"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_cohort_detach.rs".to_owned(),
                    2,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "the owned-cohort resolver seam has scheduler terminals plus focused proofs",
        ),
        (
            concat!("prepare_same_vm_owned_term_", "install"),
            BTreeMap::from([
                (
                    "crates/dreamvm-bif-inet/src/owned_reason_test_support.rs".to_owned(),
                    1,
                ),
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    11,
                ),
                (
                    "crates/dreamvm-gc/tests/process_owned_term_detach.rs".to_owned(),
                    1,
                ),
            ]),
            "the resolver-bearing ProcessHeap seam has only focused proof consumers",
        ),
        (
            concat!("prepare_same_vm_process_", "import_batch"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
                (
                    "crates/dreamvm-gc/tests/guarded_owned_term_import_batch_source_guard.rs"
                        .to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                    3,
                ),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    8,
                ),
            ]),
            "multi-source owned values have complete ProcessHeap and focused term proofs",
        ),
        (
            concat!("install_prepared_same_vm_owned_term_", "import_batch"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                    9,
                ),
            ]),
            "ProcessHeap is the sole production consumer of the atomic multi-source RegionSet installer, with focused lower proofs",
        ),
        (
            concat!("prepare_same_vm_owned_term_import_batch_", "install"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    2,
                ),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 2),
            ]),
            "only the complete-inventory ProcessHeap definition, focused proof, and atomic mailbox payload plus sequence-label importer prepare a multi-source import",
        ),
        (
            concat!("pub fn install_", "import_batch("),
            BTreeMap::from([("crates/dreamvm-gc/src/heap.rs".to_owned(), 1)]),
            "the multi-source publication terminal has one private ProcessHeap definition",
        ),
        (
            concat!(".install_", "import_batch()"),
            BTreeMap::from([
                ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
                (
                    "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                    2,
                ),
                ("crates/dreamvm-process/src/inbox.rs".to_owned(), 3),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 2),
                ("crates/dreamvm-sched/src/run_loop/mod.rs".to_owned(), 3),
                (
                    "crates/dreamvm-sched/tests/selected_fiber_eval_source_guard.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_fiber_resolver_source_guard.rs".to_owned(),
                    1,
                ),
            ]),
            "only ProcessHeap, Inbox, scheduler terminals including the atomic mailbox payload plus sequence-label importer, and focused proofs consume the multi-source terminal",
        ),
        (
            concat!("prepared.into_", "import_parts()"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                3,
            )]),
            "the prepared multi-source role cohort has only exact lower extractors",
        ),
        (
            concat!("source.into_import_heap_copy_", "transit(binding)"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                6,
            )]),
            "grouped term, module, and purpose-bound persistent-map pair sources enter transit only through atomic multi-source installers",
        ),
        (
            concat!("pub fn from_term_", "cohort("),
            BTreeMap::from([("crates/dreamvm-error/src/exception.rs".to_owned(), 1)]),
            "OwnedException has one validated cohort constructor",
        ),
        (
            concat!("OwnedException::from_term_", "cohort("),
            BTreeMap::from([
                ("crates/dreamvm-bif-crypto/src/trap_resume.rs".to_owned(), 1),
                ("crates/dreamvm-bif-password/src/nif.rs".to_owned(), 1),
                ("crates/dreamvm-error/src/exception.rs".to_owned(), 3),
                ("crates/dreamvm-error/src/lib.rs".to_owned(), 1),
                ("crates/dreamvm-error/src/resume.rs".to_owned(), 1),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 1),
            ]),
            "only focused exception and trap tests construct the opaque holder",
        ),
        (
            concat!("pub fn into_resident_install_", "parts("),
            BTreeMap::from([("crates/dreamvm-error/src/exception.rs".to_owned(), 1)]),
            "OwnedException has one typed resident extractor",
        ),
        (
            concat!(".into_resident_install_", "parts()"),
            BTreeMap::from([
                ("crates/dreamvm-error/src/exception.rs".to_owned(), 3),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "only scheduler exception terminals and focused proofs consume resident parts",
        ),
        (
            concat!("let (metadata, terms) = parts.", "into_parts()"),
            BTreeMap::from([("crates/dreamvm-error/src/exception.rs".to_owned(), 1)]),
            "the focused proof is the sole complete resident-parts extractor before scheduler wiring",
        ),
        (
            concat!("pub fn into_terms(self) -> OwnedTermCohort", "Iter"),
            BTreeMap::from([(
                "crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs".to_owned(),
                1,
            )]),
            "OwnedTermCohort exposes one allocation-free consuming iterator",
        ),
        (
            concat!("self.terms.into_", "terms()"),
            BTreeMap::from([("crates/dreamvm-interp/src/lib.rs".to_owned(), 1)]),
            "only the uncaught interpreter terminal may consume exception roles directly",
        ),
        (
            concat!("pub fn finish_", "installed("),
            BTreeMap::from([("crates/dreamvm-error/src/exception.rs".to_owned(), 1)]),
            "the opaque resident holder has one typed postcommit constructor",
        ),
        (
            concat!("metadata.finish_", "installed("),
            BTreeMap::from([
                ("crates/dreamvm-error/src/exception.rs".to_owned(), 11),
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 3),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 7),
            ]),
            "only focused proofs and exact interpreter or scheduler commits finish resident outputs",
        ),
        (
            concat!("finish_owner_minted_", "value("),
            BTreeMap::from([
                ("crates/dreamvm-error/src/exception.rs".to_owned(), 4),
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 3),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 3),
            ]),
            "only focused proofs and the infallible scheduler failure terminal mint a scalar exception",
        ),
        (
            concat!("install_resident_", "exception("),
            BTreeMap::from([
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 13),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 2),
                (
                    "crates/dreamvm-sched/tests/selected_exception_terminal_source_guard.rs"
                        .to_owned(),
                    2,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_port_upper_source_guard.rs".to_owned(),
                    1,
                ),
            ]),
            "only the interpreter and scheduler bounded resident exception terminals install the slot",
        ),
        (
            concat!("interp.visit_execution_roots_", "mut"),
            BTreeMap::from([("crates/dreamvm-sched/src/root_inventory.rs".to_owned(), 1)]),
            "only the complete scheduler RootInventory may consume ProcessImpl execution roots",
        ),
        (
            concat!("exception.visit_term_roots_", "mut(|_role, slot|"),
            BTreeMap::from([("crates/dreamvm-interp/src/lib.rs".to_owned(), 2)]),
            "the opaque resident exception visitor feeds only the ProcessImpl root visitor",
        ),
    ] {
        let actual = if expected
            .keys()
            .all(|path| path.split('/').nth(2) == Some("src"))
        {
            production_rust_source_token_census(workspace, token)
        } else {
            rust_source_token_census(workspace, token)
        };
        assert_eq!(actual, expected, "{message}");
    }

    for retired in [
        concat!(".install_prepared_same_vm_module_", "literal("),
        concat!(".install_prepared_same_vm_module_literal_with_", "fault("),
        concat!(".prepare_same_vm_module_literal_", "install("),
        concat!(".prepare_same_vm_module_literal_process_", "import("),
        concat!(".into_module_literal_", "storage()"),
    ] {
        assert!(
            rust_source_token_census(workspace, retired).is_empty(),
            "the single activated-literal authority `{retired}` must stay deleted"
        );
    }

    let error_source = fs::read_to_string(workspace.join("crates/dreamvm-error/src/exception.rs"))
        .expect("exception source");
    let owned_exception_storage = error_source
        .split_once(concat!("pub struct Owned", "Exception {"))
        .expect("opaque OwnedException declaration")
        .1
        .split_once('}')
        .expect("OwnedException body")
        .0;
    assert!(
        !owned_exception_storage.contains("pub "),
        "OwnedException storage must remain private behind the validated cohort constructor"
    );
    let resident_exception_storage = error_source
        .split_once(concat!("pub struct Resident", "Exception {"))
        .expect("opaque ResidentException declaration")
        .1
        .split_once('}')
        .expect("ResidentException body")
        .0;
    assert!(
        !resident_exception_storage.contains("pub "),
        "ResidentException storage must remain private behind the complete root visitor"
    );
    assert!(!resident_exception_storage.contains("terms: [Term;"));
    assert!(!resident_exception_storage.contains(": Term,"));
    assert!(!resident_exception_storage.contains("OffHeapTerm"));

    let interp_source = fs::read_to_string(workspace.join("crates/dreamvm-interp/src/lib.rs"))
        .expect("interpreter source");
    assert!(interp_source.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    exception: Option<ResidentException>,"
    ));
    let pending_exception_from = interp_source
        .split_once("pub struct PendingExceptionFrom {")
        .expect("PendingExceptionFrom declaration")
        .1
        .split_once("\n}")
        .expect("PendingExceptionFrom body")
        .0;
    assert!(pending_exception_from.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    class: dreamvm_error::Class,"
    ));
    assert!(
        pending_exception_from
            .contains("#[cfg(feature = \"term-heap-kernel-migration\")]\n    value: ProcessWord,")
    );
    let pending_declaration_prefix = interp_source
        .split_once("pub struct PendingExceptionFrom {")
        .expect("PendingExceptionFrom declaration")
        .0
        .rsplit_once("/// A pending")
        .expect("PendingExceptionFrom documentation boundary")
        .1;
    assert!(
        pending_declaration_prefix
            .contains("#[cfg_attr(not(feature = \"term-heap-kernel-migration\"), derive(Clone))]")
    );

    let term_storage = fs::read_to_string(
        workspace.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"),
    )
    .expect("RegionSet storage source");
    let classifier = term_storage
        .split_once(concat!("pub fn detach_process_message_", "root_batch("))
        .and_then(|(_, suffix)| suffix.split_once("fn detach_fragment_root_batch_with_fault("))
        .map(|(body, _)| body)
        .expect("typed message classifier body");
    assert!(classifier.contains("crate::atom_registry::resolve(index)"));
    assert!(!classifier.contains("atom_registry::intern"));
    let inline_installer = term_storage
        .split_once(concat!("pub fn install_detached_", "term("))
        .and_then(|(_, suffix)| {
            suffix.split_once(concat!("pub fn install_detached_mailbox_", "cohort("))
        })
        .map(|(body, _)| body)
        .expect("detached inline installer body");
    assert!(inline_installer.contains("self.atom_word(&atom)"));
    assert!(!inline_installer.contains("atom_registry::intern"));

    let term_lifecycle = fs::read_to_string(
        workspace.join("crates/dreamvm-term/src/execution_word/fragment_lifecycle.rs"),
    )
    .expect("Fragment lifecycle source");
    let owned_prepare = term_lifecycle
        .split_once(concat!("pub fn prepare_same_vm_process_", "install"))
        .and_then(|(_, suffix)| suffix.split_once("#[cfg(test)]"))
        .map(|(body, _)| body)
        .expect("owned-term preparation body");
    assert!(owned_prepare.contains("resolve_atom"));
    assert!(owned_prepare.contains("AtomIdentityMismatch"));
    assert!(!owned_prepare.contains("atom_registry::intern"));
    assert_eq!(
        term_lifecycle
            .matches(concat!("FragmentHeapCopyBacking::", "Shared("))
            .count(),
        12,
        "shared backing matches are confined to owned and module-literal transit roles and their qualified source seams"
    );
    assert_eq!(
        term_storage
            .matches(concat!("prepare_shared_fragment_heap_copy_", "transit"))
            .count(),
        2,
        "the general selected-root transit has one definition and one detached-root consumer"
    );
    assert_eq!(
        term_storage
            .matches(concat!("prepare_shared_owned_cohort_heap_copy_", "transit"))
            .count(),
        2,
        "the shared cohort transit has one definition and one install consumer"
    );

    let prepare = rust_source_token_census(workspace, concat!("prepare_fragment_root_", "install"));
    assert_eq!(
        prepare,
        BTreeMap::from([
            ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
            (
                "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                19,
            ),
            ("crates/dreamvm-process/src/inbox.rs".to_owned(), 1),
            ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 1),
        ]),
        "the opaque ProcessHeap preparation seam has the exact Inbox producer plus focused proofs"
    );

    let install = rust_source_token_census(workspace, concat!("install_prepared_", "fragment"));
    assert_eq!(
        install,
        BTreeMap::from([
            ("crates/dreamvm-gc/src/heap.rs".to_owned(), 1),
            (
                "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                12,
            ),
        ]),
        "the move-only prepared installer has only the focused transaction consumers"
    );
}

#[test]
fn trap_resume_capabilities_are_pinned_before_scheduler_publication() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");

    assert_eq!(
        rust_source_token_census(workspace, concat!("build_trap_return_tuple2_", "atoms("),),
        BTreeMap::from([
            (
                "crates/dreamvm-gc/tests/process_heap_region_set_authority.rs".to_owned(),
                1,
            ),
            (
                "crates/dreamvm-term/src/execution_word/term_domain.rs".to_owned(),
                5,
            ),
        ]),
        "the private tuple builder has only its definition and focused proofs before scheduler wiring"
    );
    assert_eq!(
        production_rust_identifier_census(workspace, concat!("ResumeContext::", "new(")),
        BTreeMap::from([("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1,)]),
        "only the selected scheduler settlement item may mint a production resume context"
    );
    assert_eq!(
        production_rust_identifier_census(workspace, concat!("ResumeDestination ", "for")),
        BTreeMap::from([("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1,)]),
        "only the selected scheduler adapter may implement the production resume destination"
    );
    assert_eq!(
        production_rust_source_token_census(
            workspace,
            concat!("TermBuildRootMap::from_complete_inventory_", "ordinals("),
        ),
        BTreeMap::from([
            ("crates/dreamvm-bif-asn1/src/lib.rs".to_owned(), 1),
            (
                "crates/dreamvm-bif-crypto/src/certificate_result.rs".to_owned(),
                2,
            ),
            (
                "crates/dreamvm-bif-inet/src/owned_reason_test_support.rs".to_owned(),
                1,
            ),
            (
                "crates/dreamvm-bif-inet/src/selected_controlling_process.rs".to_owned(),
                1,
            ),
            ("crates/dreamvm-bif-erlang/src/counters.rs".to_owned(), 2),
            ("crates/dreamvm-bif-traits/src/selected.rs".to_owned(), 7),
            ("crates/dreamvm-etf/src/selected_decode.rs".to_owned(), 1),
            ("crates/dreamvm-fiber/src/registry.rs".to_owned(), 1),
            ("crates/dreamvm-gc/src/heap.rs".to_owned(), 2),
            (
                "crates/dreamvm-messaging/src/selected_delivery.rs".to_owned(),
                1,
            ),
            ("crates/dreamvm-nif/src/selected.rs".to_owned(), 2),
            (
                "crates/dreamvm-node-substrate/src/native_callback.rs".to_owned(),
                1,
            ),
            ("crates/dreamvm-process/src/resident_ops.rs".to_owned(), 2),
            (
                "crates/dreamvm-resources/src/socket_delivery.rs".to_owned(),
                1,
            ),
            ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 2,),
            ("crates/dreamvm-sched/src/root_inventory.rs".to_owned(), 16,),
            (
                "crates/dreamvm-term/src/execution_word/region_set/storage.rs".to_owned(),
                28,
            ),
            (
                "crates/dreamvm-term/src/execution_word/region_set/storage/binary_match_range_evidence.rs"
                    .to_owned(),
                3,
            ),
        ]),
        "only typed transaction proofs and complete-inventory composition mint local-root maps",
    );

    let drain = fs::read_to_string(workspace.join("crates/dreamvm-sched/src/run_loop/drain.rs"))
        .expect("scheduler drain source");
    let drain_lexical = rust_lexical_code(&drain);
    let destination_marker = "impl ResumeDestination for ParkedTrapResumeDestination<'_>";
    assert!(lexical_item_has_cfg(
        &drain,
        &drain_lexical,
        destination_marker,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    ));
    let destination = lexical_rust_item(&drain_lexical, destination_marker);
    assert!(
        destination
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .starts_with("impl ResumeDestination for ParkedTrapResumeDestination<'_> {")
    );
    assert_eq!(destination.matches("ResumeDestination for").count(), 1);
    assert!(!destination.contains("ResumeContext::new("));
    let settlement_marker = "fn resolve_ready_trap_completion(";
    assert!(lexical_item_has_cfg(
        &drain,
        &drain_lexical,
        settlement_marker,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    ));
    let settlement = lexical_rust_item(&drain_lexical, settlement_marker);
    assert_eq!(settlement.matches("ResumeContext::new(").count(), 1);
    assert!(!settlement.contains("impl ResumeDestination for"));

    let error = fs::read_to_string(workspace.join("crates/dreamvm-error/src/lib.rs"))
        .expect("error trap protocol source");
    let error_production = without_test_items(&rust_lexical_code(&error));
    assert!(!error_production.contains(concat!("ResumeContext::", "new(")));
    assert!(!error_production.contains(concat!("impl ResumeDestination ", "for")));
    let resume_surface = error_production
        .split_once("pub trait ResumeDestination {")
        .and_then(|(_, suffix)| suffix.split_once("pub struct ResumeDisposition {"))
        .map(|(surface, _)| surface)
        .expect("bounded resume capability surface");
    for forbidden in [
        "ExecutionWord",
        "RegionSetOwner",
        "ProcessHeap",
        "AtomIndex",
    ] {
        assert!(
            !resume_surface.contains(forbidden),
            "the resume context must not expose raw authority `{forbidden}`"
        );
    }
    for raw_term_spelling in [
        "dreamvm_term::Term,",
        "dreamvm_term::Term)",
        "dreamvm_term::Term>",
        "-> dreamvm_term::Term",
    ] {
        assert!(
            !resume_surface.contains(raw_term_spelling),
            "the resume context must not expose an owning Term through `{raw_term_spelling}`"
        );
    }

    for (token, expected, message) in [
        (
            concat!("publish_parked_trap_", "return_build("),
            BTreeMap::from([
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 1),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 4),
                (
                    "crates/dreamvm-sched/tests/selected_mailbox_await_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_pg_provider_source_guard.rs".to_owned(),
                    1,
                ),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "one holder-aware interpreter publisher owns every selected trap return, including the mailbox-await terminal and its focused guard",
        ),
        (
            concat!("install_parked_trap_", "return("),
            BTreeMap::from([
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 5),
                ("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "the private ResumeDestination and list_dir purpose terminal have exact scheduler return transaction callers plus one focused guard",
        ),
        (
            concat!("publish_parked_trap_", "exception("),
            BTreeMap::from([
                ("crates/dreamvm-interp/src/lib.rs".to_owned(), 1),
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 3),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    3,
                ),
            ]),
            "one holder-aware interpreter publisher owns every selected trap exception",
        ),
        (
            concat!("install_parked_trap_", "exception("),
            BTreeMap::from([
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 2),
                ("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    1,
                ),
            ]),
            "the private ResumeDestination has exact scheduler exception transaction callers",
        ),
        (
            concat!("finish_parked_trap_", "resume("),
            BTreeMap::from([
                ("crates/dreamvm-sched/src/process_kernel.rs".to_owned(), 7),
                ("crates/dreamvm-sched/src/run_loop/drain.rs".to_owned(), 1),
                (
                    "crates/dreamvm-sched/tests/selected_trap_resume_terminal_source_guard.rs"
                        .to_owned(),
                    2,
                ),
            ]),
            "the Ready tail and exact scheduler terminals consume parked resident resumes",
        ),
    ] {
        assert_eq!(
            rust_source_token_census(workspace, token),
            expected,
            "{message}"
        );
    }

    let term =
        fs::read_to_string(workspace.join("crates/dreamvm-term/src/execution_word/term_domain.rs"))
            .expect("term-domain source");
    let term_lexical = rust_lexical_code(&term);
    let tuple_builder =
        lexical_rust_item(&term_lexical, "fn build_trap_return_tuple2_atoms_inner(");
    assert_eq!(tuple_builder.matches("atom_registry::resolve(").count(), 1);
    for forbidden in ["atom_registry::intern", "AtomTable", "ExecutionWord::from"] {
        assert!(
            !tuple_builder.contains(forbidden),
            "the trap tuple builder must consume pre-resolved atom authority, not `{forbidden}`"
        );
    }
}

#[test]
fn current_term_ref_capabilities_have_exact_recursive_callers() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let process_path = workspace.join("crates/dreamvm-process/src/resident_ops.rs");
    let process = fs::read_to_string(process_path).expect("ResidentOps source");

    assert_eq!(
        process
            .matches("\ntrait CurrentProcessHeapBackend {")
            .count(),
        1,
        "the current heap semantic backend must remain private"
    );
    assert!(!process.contains("pub trait CurrentProcessHeapBackend"));
    assert_eq!(
        process
            .matches("impl CurrentProcessHeapBackend for dreamvm_gc::ProcessTermScope<'_>")
            .count(),
        1,
        "only ProcessTermScope may implement current heap semantic authority"
    );
    assert_eq!(
        process.matches(concat!("with_atom_", "word(")).count(),
        8,
        "the private atom mint remains confined to the two lexical backends and their proof"
    );
    for definition in [
        "pub fn with_exact_current_term_ref<R>(",
        "pub fn with_exact_current_term_ref_pair<R>(",
        "pub fn with_exact_current_hibernate_ok<R>(",
    ] {
        assert_eq!(
            process.matches(definition).count(),
            1,
            "each exact-current forwarding seam has one definition"
        );
    }

    let unary = rust_source_token_census(workspace, concat!("with_exact_current_", "term_ref("));
    assert_eq!(
        unary,
        BTreeMap::new(),
        "the retired unary semantic reader must have no production caller"
    );

    let pair =
        rust_source_token_census(workspace, concat!("with_exact_current_", "term_ref_pair("));
    assert_eq!(
        pair,
        BTreeMap::new(),
        "pair admission must not grow a sibling semantic caller before its complete consumer"
    );

    let hibernate_ok =
        rust_source_token_census(workspace, concat!("with_exact_current_hibernate_", "ok("));
    assert_eq!(
        hibernate_ok,
        BTreeMap::new(),
        "the retired hibernate scalar-mint seam must have no production caller"
    );

    let direct_region_owner = rust_source_token_census(
        workspace,
        concat!(".region_set.start_or_resume_lexical_", "semantic_pair("),
    );
    assert_eq!(
        direct_region_owner,
        BTreeMap::from([("crates/dreamvm-gc/src/heap.rs".to_owned(), 1,)]),
        "only the GC ProcessTermScope wrapper may call the live RegionSet owner backend"
    );

    let term_storage = fs::read_to_string(
        workspace.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"),
    )
    .expect("RegionSet storage source");
    assert_eq!(
        term_storage
            .matches(concat!("pub fn start_or_resume_lexical_", "semantic_pair("))
            .count(),
        1,
        "term exposes one doc-hidden lower owner projection backend"
    );

    let guards = fs::read_to_string(workspace.join("crates/dreamvm-interp/src/dispatch/guards.rs"))
        .expect("interpreter guard source");
    for definition in ["is_eq_exact", "is_ne_exact"] {
        let selector = format!(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub(crate) fn {definition}"
        );
        assert!(
            guards.contains(&selector),
            "legacy `{definition}` must be absent from selected compilation"
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn process_heap_region_set_is_joined_to_its_scheduler_term_domain() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let immediate = heap.with_term_scope(|scope| scope.small(42).unwrap());
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut root = immediate;
        let commit = heap
            .collect_with_region_root_inventory(&lease, kind, |admission| {
                admission.admit(root).unwrap();
                let mut roots = Rootset::with_capacity(1);
                roots.push(&mut root);
                Ok::<_, core::convert::Infallible>((roots, ProcessRegionPostCollection::none()))
            })
            .unwrap();
        assert_eq!(commit.stats.total_kept(), 0);
        assert!(!commit.retirement_incident);
        assert_eq!(root, immediate);
        assert_eq!(heap.young_len(), 0);
        assert_eq!(heap.old_len(), 0);
        assert_eq!(heap.bin_vheap(), 0);
        assert_eq!(heap.bin_old_vheap(), 0);
        if kind == RegionSetCollectionKind::Hibernate {
            assert_eq!(heap.young_limit(), INITIAL_HEAP_SIZE);
            assert_eq!(heap.old_limit(), 0);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_collections_settle_all_five_binary_vheap_words_from_physical_totals() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        assert_eq!(
            heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(75_113)),
            dreamvm_gc::BIN_VH_MIN_SIZE
        );
        let mut root = install_resident_binary(&mut heap, &lease, vec![0x5a; 65]);
        let before = heap.observation();
        assert_eq!(before.bin_vheap, 65 / core::mem::size_of::<usize>());
        assert_eq!(before.bin_old_vheap, 0);
        assert_eq!(before.min_bin_vheap_size, 75_113);

        heap.collect_with_region_root_inventory(&lease, kind, |admission| {
            admission.admit(root).unwrap();
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut root);
            Ok::<_, core::convert::Infallible>((roots, ProcessRegionPostCollection::none()))
        })
        .unwrap();
        let after = heap.observation();
        assert_eq!(after.min_bin_vheap_size, 75_113);
        assert_eq!(after.bin_vheap_size, 75_113);
        match kind {
            RegionSetCollectionKind::Minor => {
                assert_eq!(after.bin_vheap, 0);
                assert_eq!(after.bin_old_vheap, 65 / core::mem::size_of::<usize>());
                assert_eq!(after.bin_old_vheap_size, dreamvm_gc::BIN_VH_MIN_SIZE);
            }
            RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
                assert_eq!(after.bin_vheap, 65 / core::mem::size_of::<usize>());
                assert_eq!(after.bin_old_vheap, 0);
                assert_eq!(after.bin_old_vheap_size, 75_113);
            }
        }
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(term.as_binary_bytes().unwrap().unwrap().len(), 65)
                })
                .unwrap()
        });
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn process_term_ref_is_lexical_owner_joined_and_read_only() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let atom = dreamvm_term::atom_registry::intern("process_term_ref_atom");
    let (small, atom_word, nil) = heap.with_term_scope(|scope| {
        (
            scope.small(-17).unwrap(),
            scope.atom(&atom).unwrap(),
            scope.nil(),
        )
    });

    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(small, |term| {
                assert_eq!(term.as_small(), Some(-17));
                assert!(term.atom_registry_index().is_none());
                assert!(!term.is_nil());
            })
            .unwrap();
        scope
            .with_term_ref(atom_word, |term| {
                assert_eq!(term.atom_registry_index(), Some(atom.index()));
                assert_eq!(term.as_small(), None);
                assert!(!term.is_nil());
            })
            .unwrap();
        scope
            .with_term_ref(nil, |term| {
                assert!(term.is_nil());
                assert_eq!(term.as_small(), None);
                assert!(term.atom_registry_index().is_none());
            })
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn direct_term_builder_commits_complete_inventory_and_unpublished_result_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut first = heap.with_term_scope(|scope| scope.nil());
    let first_plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(11)?;
        let result = builder.tuple(&[value])?;
        builder.select_result(result)
    })
    .unwrap();
    let first_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    first_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    first_commit.into_parts().0.publish_into(&mut first);

    let mut second = heap.with_term_scope(|scope| scope.nil());
    let second_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let nil = builder.nil()?;
        let result = builder.cons(existing, nil)?;
        builder.select_result(result)
    })
    .unwrap();
    let second_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    second_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(first).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut first);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    second_commit.into_parts().0.publish_into(&mut second);

    let stale = [first, second];
    let policy_before = heap.observation();
    let mut output = heap.with_term_scope(|scope| scope.small(97).unwrap());
    let output_before = output;
    let result_plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        let second = builder.existing(roots.get(1).unwrap())?;
        let marker = builder.small(29)?;
        let tail = builder.cons(second, marker)?;
        let result = builder.tuple(&[first, tail])?;
        builder.select_result(result)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    result_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1]))
                        .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(first).unwrap();
                        admission.admit(second).unwrap();
                        let mut roots = Rootset::with_capacity(2);
                        roots.push(&mut first);
                        roots.push(&mut second);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let (built, constructed_objects, constructed_words, retirement_incident) = commit.into_parts();
    built.publish_into(&mut output);
    assert_eq!(constructed_objects, 2);
    assert_eq!(constructed_words, 5);
    assert!(!retirement_incident);
    assert_ne!(output, output_before);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    heap.with_term_scope(|mut scope| {
        for word in stale {
            assert!(scope.with_term_ref(word, |_| ()).is_err());
        }
        for word in [first, second] {
            scope.with_term_ref(word, |_| ()).unwrap();
        }
        scope
            .with_term_ref(output, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                tuple
                    .with_tuple_element(0, |first| {
                        assert_eq!(first.tuple_arity().unwrap(), Some(1));
                        first
                            .with_tuple_element(0, |value| {
                                assert_eq!(value.as_small(), Some(11));
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                tuple
                    .with_tuple_element(1, |tail| {
                        tail.with_cons(|second, marker| {
                            second
                                .with_cons(|head, nil| {
                                    assert_eq!(head.tuple_arity().unwrap(), Some(1));
                                    assert!(nil.is_nil());
                                })
                                .unwrap()
                                .unwrap();
                            assert_eq!(marker.as_small(), Some(29));
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });

    let stable_roots = [first, second];
    let stable_output = output;
    let stable_policy = heap.observation();
    let failure_plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(first)
    })
    .unwrap();
    let failure_map = TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_term_build(
            &lease,
            failure_plan,
            failure_map,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            |_admission| -> Result<Rootset<'_>, core::convert::Infallible> {
                unreachable!("root-map rejection precedes inventory admission")
            },
        ) {
            Ok(_) => panic!("a plan cannot outnumber its typed local-root map"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionTermBuildPreparationFailure::Plan(
            dreamvm_term::TermBuildPlanPreparationRejection::RootMapArity {
                expected: 2,
                observed: 1,
            }
        )
    ));
    assert_eq!([first, second], stable_roots);
    assert_eq!(output, stable_output);
    assert_eq!(heap.observation(), stable_policy);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn direct_binary_builder_settles_all_five_vheap_policy_words_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));
    let policy_before = heap.observation();
    let output = install_resident_binary(&mut heap, &lease, vec![0x5a; 65]);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap + 65 / 8);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| scope.with_term_ref(output, |term| assert!(!term.is_nil())))
        .unwrap();
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn direct_bitstring_builder_rewrites_complete_inventory_and_settles_vheap_policy() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));

    let mut live = heap.with_term_scope(|scope| scope.nil());
    let seed = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let marker = builder.small(29)?;
        let tuple = builder.tuple(&[marker])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let seed_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    seed,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    seed_commit.into_parts().0.publish_into(&mut live);

    let stale = live;
    let policy_before = heap.observation();
    let mut bytes = vec![0x5a; 65];
    *bytes.last_mut().unwrap() = 0x80;
    let payload = OwnedBitstringBytes::try_from_vec(bytes, 513).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let bitstring = builder.bitstring(payload)?;
        builder.select_result(bitstring)
    })
    .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(live).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut live);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    commit.into_parts().0.publish_into(&mut output);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap + 65 / 8);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        assert!(scope.with_term_ref(stale, |_| ()).is_err());
        scope
            .with_term_ref(live, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
        scope
            .with_term_ref(output, |bitstring| assert!(!bitstring.is_nil()))
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn trap_tuple2_builder_installs_one_owner_joined_semantic_result() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let ok = atom_registry::intern("ok");
    let closed = atom_registry::intern("closed");
    let detached = lease.build_trap_return_tuple2_atoms(&ok, &closed).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut unpublished = heap.with_term_scope(|scope| scope.nil());

    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_detached_term(detached, &mut unpublished)
    })
    .unwrap();

    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(unpublished, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                tuple
                    .with_tuple_element(0, |first| {
                        assert_eq!(first.atom_registry_index(), Some(ok.index()));
                    })
                    .unwrap()
                    .expect("the trap return has its first atom field");
                tuple
                    .with_tuple_element(1, |second| {
                        assert_eq!(second.atom_registry_index(), Some(closed.index()));
                    })
                    .unwrap()
                    .expect("the trap return has its second atom field");
            })
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn process_heap_fragment_installer_couples_complete_roots_exports_and_policy() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut roots = heap.with_term_scope(|scope| {
        [
            scope.small(11).unwrap(),
            scope.small(22).unwrap(),
            scope.nil(),
        ]
    });
    let roots_before_success = roots;
    let mut exported =
        heap.with_term_scope(|scope| [scope.small(91).unwrap(), scope.small(92).unwrap()]);
    let policy_before = heap.observation();
    let fragment = sealed_two_root_fragment(&fragment_domain);

    let commit = heap
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut rootset = Rootset::with_capacity(roots.len());
                    for slot in &mut roots {
                        admission.admit(*slot).unwrap();
                        rootset.push(slot);
                    }
                    Ok::<_, core::convert::Infallible>(rootset)
                })
                .unwrap();
            installer.install_prepared_fragment(fragment, &mut exported)
        })
        .unwrap();
    assert_eq!(commit.report.exported_roots, 2);
    assert_eq!(commit.report.replacement_young_binary_words, 0);
    assert_eq!(commit.report.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    assert_ne!(exported[0], exported[1]);
    assert_eq!(roots, roots_before_success);
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(exported[0], |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the tuple child is a cons");
                    })
                    .unwrap()
                    .expect("the payload root is a one-tuple");
            })
            .unwrap();
    });
    let mut sibling_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut foreign_callback_ran = false;
    let foreign = sibling_heap.with_term_scope(|mut scope| {
        scope.with_term_ref(exported[0], |_term| {
            foreign_callback_ran = true;
        })
    });
    assert!(foreign.is_err());
    assert!(!foreign_callback_ran);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, 0);
    assert_eq!(policy_after.bin_old_vheap, 0);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    let prepared_but_unconsumed = sealed_two_root_fragment(&fragment_domain);
    let live_before_prepare_failure = fragment_domain.lifecycle_snapshot().live_registrations;
    heap.with_term_scope(|mut scope| {
        let failure = match scope.prepare_fragment_root_install(&lease, |_admission| {
            Err::<Rootset<'_>, _>("injected inventory refusal")
        }) {
            Ok(_) => panic!("injected inventory refusal must reject preparation"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure,
            dreamvm_gc::ProcessRegionFragmentInstallPreparationFailure::Inventory(
                "injected inventory refusal"
            )
        ));
    });
    assert_eq!(
        fragment_domain.lifecycle_snapshot().live_registrations,
        live_before_prepare_failure,
        "inventory preparation failure must not consume the staged source"
    );

    let roots_before = roots;
    let exported_before = exported;
    let policy_before_mismatch = heap.observation();
    let retirements_before = fragment_domain.lifecycle_snapshot().retirements;
    let mut short_export = [roots[0]];
    let short_export_before = short_export;
    let failure = heap
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut rootset = Rootset::with_capacity(roots.len() + exported.len());
                    for slot in roots.iter_mut().chain(exported.iter_mut()) {
                        admission.admit(*slot).unwrap();
                        rootset.push(slot);
                    }
                    Ok::<_, core::convert::Infallible>(rootset)
                })
                .unwrap();
            installer.install_prepared_fragment(prepared_but_unconsumed, &mut short_export)
        })
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::ExportedRootCountMismatch {
            expected: 1,
            observed: 2,
        }
    );
    assert!(!failure.retirement_incident);
    assert_eq!(roots, roots_before);
    assert_eq!(exported, exported_before);
    assert_eq!(short_export, short_export_before);
    assert_eq!(heap.observation(), policy_before_mismatch);
    assert_eq!(
        fragment_domain.lifecycle_snapshot().retirements,
        retirements_before + 1
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn same_vm_owned_term_install_resolves_atoms_and_preserves_shared_sources() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();

    let mut owned_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let owned_tuple = owned_roots.next().unwrap();
    let owned_cons = owned_roots.next().unwrap();
    assert!(owned_roots.next().is_none());
    let surviving_tuple = owned_tuple.clone();

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_two_root_fragment(&fragment_domain),
                &mut existing,
            )
        })
        .unwrap();
    let stale_existing = existing;
    let policy_before = destination.observation();
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    let mut shared_resolver_calls = 0_usize;
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    owned_tuple,
                    |_| -> Result<AtomIndex, Infallible> {
                        shared_resolver_calls += 1;
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap();
            installer.install(&mut installed)
        })
        .unwrap();
    assert_eq!(shared_resolver_calls, 0);
    assert_eq!(commit.report.exported_roots, 1);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(destination.observation().bin_vheap, policy_before.bin_vheap);
    assert_eq!(
        destination.observation().bin_old_vheap,
        policy_before.bin_old_vheap
    );
    assert_eq!(
        destination.observation().bin_vheap_size,
        policy_before.bin_vheap_size
    );
    assert_eq!(
        destination.observation().bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        destination.observation().min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    destination.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        scope
            .with_term_ref(installed, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the installed owned tuple retains its cons child");
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });

    let mut second_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut second_slot = second_destination.with_term_scope(|scope| scope.nil());
    second_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    surviving_tuple,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut second_slot)
        })
        .unwrap();
    second_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(second_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
    drop(owned_cons);

    let destination_atom = AtomIndex::pack("owned_install_atom".parse().unwrap(), 91, 8);
    let canonical = destination_atom.atom().clone();
    let mut atom_slot = destination.with_term_scope(|scope| scope.nil());
    let mut atom_resolver_calls = 0_usize;
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    OwnedTerm::portable_atom(canonical.clone()),
                    |atom| {
                        atom_resolver_calls += 1;
                        assert_eq!(&atom, destination_atom.atom());
                        Ok::<_, Infallible>(destination_atom.clone())
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut atom_slot)
        })
        .unwrap();
    assert_eq!(atom_resolver_calls, 1);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(atom_slot, |atom| {
                assert_eq!(atom.atom_registry_index(), Some(destination_atom.index()));
            })
            .unwrap();
    });

    let mut inventory_ran = false;
    let policy_before_resolution_failure = destination.observation();
    let failure = destination.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_install(
            &lease,
            OwnedTerm::portable_atom(canonical.clone()),
            |_| Err::<AtomIndex, _>("resolver refused"),
            |_admission| {
                inventory_ran = true;
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            },
        ) {
            Ok(_) => panic!("a failed resolver must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm(
            OwnedTermInstallPreparationRejection::AtomResolution("resolver refused")
        )
    ));
    assert!(!inventory_ran);
    assert_eq!(destination.observation(), policy_before_resolution_failure);

    let wrong_atom = AtomIndex::pack("wrong_owned_atom".parse().unwrap(), 7, 0);
    let mismatch = destination.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_install(
            &lease,
            OwnedTerm::portable_atom(canonical),
            |_| Ok::<_, Infallible>(wrong_atom),
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("a mismatched atom identity must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        mismatch,
        dreamvm_gc::ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm(
            OwnedTermInstallPreparationRejection::AtomIdentityMismatch
        )
    ));

    for owned in [
        OwnedTerm::portable_small(-9).unwrap(),
        OwnedTerm::portable_nil(),
    ] {
        let mut slot = destination.with_term_scope(|scope| scope.nil());
        destination
            .with_term_scope(|mut scope| {
                scope
                    .prepare_same_vm_owned_term_install(
                        &lease,
                        owned,
                        |_| -> Result<AtomIndex, Infallible> {
                            unreachable!("small and nil do not resolve atoms")
                        },
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .install(&mut slot)
            })
            .unwrap();
    }

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let foreign_owned = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let foreign_survivor = foreign_owned.clone();
    let foreign_lifecycle_before = foreign_fragment_domain.lifecycle_snapshot();
    let existing_before_foreign = existing;
    let slot_before_foreign = installed;
    let output_before_foreign = atom_slot;
    let policy_before_foreign = destination.observation();
    let foreign_failure = destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    foreign_owned,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + 1);
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        admission.admit(installed).unwrap();
                        roots.push(&mut installed);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install(&mut atom_slot)
        })
        .unwrap_err();
    assert_eq!(
        foreign_failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(existing, existing_before_foreign);
    assert_eq!(installed, slot_before_foreign);
    assert_eq!(atom_slot, output_before_foreign);
    assert_eq!(destination.observation(), policy_before_foreign);
    let foreign_lifecycle_rejected = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_rejected.admission_attempts,
        foreign_lifecycle_before.admission_attempts + 1
    );
    assert_eq!(
        foreign_lifecycle_rejected.admitted_candidates,
        foreign_lifecycle_before.admitted_candidates
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_registrations,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_rejected.retirements,
        foreign_lifecycle_before.retirements
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_backing_requested_bytes,
        foreign_lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_backing_requested_allocations,
        foreign_lifecycle_before.live_backing_requested_allocations
    );

    let mut foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_slot = foreign_destination.with_term_scope(|scope| scope.nil());
    foreign_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_slot)
        })
        .unwrap();
    let foreign_lifecycle_after = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_after.live_registrations + 1,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_after.retirements,
        foreign_lifecycle_before.retirements + 1
    );
    foreign_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(foreign_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn activated_module_literal_batch_installs_through_complete_process_roots() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();
    let literal = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let cohort = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(1),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut existing,
                )
        })
        .unwrap();
    let stale_existing = existing;
    let policy_before = destination.observation();
    let prepared = prepare_literal_roles(&cohort, &[0], &lease);
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap();
            installer.install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(report.exported_roots, 1);
    assert_eq!(report.imported_young_binary_words, 0);
    assert_eq!(report.imported_young_binary_leases, 0);
    let mut output = destination.with_term_scope(|scope| scope.nil());
    built
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    let policy_after = destination.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    destination.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope.with_term_ref(output, |_| ()).unwrap();
    });

    let mut second_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut second_output = second_destination.with_term_scope(|scope| scope.nil());
    let surviving_source = prepare_literal_roles(&cohort, &[0], &lease);
    second_destination.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_same_vm_module_literal_batch_install(&lease, surviving_source, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install()
            .unwrap();
        commit
            .into_parts()
            .0
            .into_values()
            .next()
            .unwrap()
            .publish_into(&mut second_output);
    });
    second_destination.with_term_scope(|mut scope| {
        scope.with_term_ref(second_output, |_| ()).unwrap();
    });

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm);
    let (_foreign_domain, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let foreign_before = foreign_destination.observation();
    let source_role = cohort.roles().first().unwrap();
    let failure =
        match ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![cohort.select_role(source_role).unwrap()],
            &foreign_lease,
        ) {
            Ok(_) => panic!("a foreign activated literal must not prepare"),
            Err(failure) => failure,
        };
    assert_eq!(
        failure,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    );
    assert_eq!(foreign_destination.observation(), foreign_before);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn activated_module_literal_batch_preserves_alias_locus_and_hamt_roles() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let first_equal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let second_equal = first_equal.clone();
    let hamt = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let tuple_cohort = lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&first_equal),
                ModuleLiteralInput::etf(&second_equal),
            ],
            activation(2),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let hamt_cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&hamt)], activation(3), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let tuple_roles = tuple_cohort.roles();
    let hamt_roles = hamt_cohort.roles();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[1]).unwrap(),
                hamt_cohort.select_role(&hamt_roles[0]).unwrap(),
            ],
            &lease,
        )
        .unwrap();

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let stale_existing = existing;
    let policy_before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(built.len(), 4);
    assert_eq!(report.exported_roots, 3);
    assert_eq!(report.imported_young_binary_words, 0);
    assert_eq!(report.imported_young_binary_leases, 0);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    let mut outputs = heap.with_term_scope(|scope| [scope.nil(); 4]);
    for (built, slot) in built.into_values().zip(outputs.iter_mut()) {
        built.publish_into(slot);
    }
    assert_eq!(outputs[0], outputs[1], "repeated roles preserve one alias");
    assert_ne!(
        outputs[0], outputs[2],
        "equal values at distinct image loci remain distinct"
    );
    heap.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[2], |left, right| {
                assert_eq!(left.tuple_arity().unwrap(), Some(1));
                assert_eq!(right.tuple_arity().unwrap(), Some(1));
                left.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
                right
                    .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        scope.with_term_ref(outputs[3], |_| ()).unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn activated_module_literal_batch_foreign_vm_rejects_before_inventory() {
    use core::convert::Infallible;

    let source_vm = VmIdentityDomain::new();
    let source_runtime = VmIdentityRuntimeOwner::new(source_vm.clone());
    let (_source_domain, source_lease) = source_runtime.claim_term_domain_owner().unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)]);
    let source_cohort = source_lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(4),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let destination_vm = VmIdentityDomain::new();
    let destination_runtime = VmIdentityRuntimeOwner::new(destination_vm);
    let (_destination_domain, destination_lease) =
        destination_runtime.claim_term_domain_owner().unwrap();
    let destination = ProcessHeap::new_in_term_domain(&destination_lease).unwrap();
    let policy_before = destination.observation();
    let source_role = source_cohort.roles().first().unwrap();
    let failure =
        match ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![source_cohort.select_role(source_role).unwrap()],
            &destination_lease,
        ) {
            Ok(_) => panic!("a foreign activated batch must not prepare"),
            Err(failure) => failure,
        };
    assert_eq!(
        failure,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    );
    assert_eq!(destination.observation(), policy_before);

    let mut source_heap = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
    let surviving_source = prepare_literal_roles(&source_cohort, &[0], &source_lease);
    let committed = source_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(
                    &source_lease,
                    surviving_source,
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, _, _) = committed.into_parts();
    let mut output = source_heap.with_term_scope(|scope| scope.nil());
    built
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    source_heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(output, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn same_vm_owned_term_cohort_installs_aliases_and_immediates_atomically() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();

    let mut owned = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let tuple = owned.next().unwrap();
    let cons = owned.next().unwrap();
    assert!(owned.next().is_none());
    let ok = AtomIndex::pack("ok".parse().unwrap(), 117, 9);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let stale_existing = existing;
    let policy_before = heap.observation();
    let mut outputs =
        heap.with_term_scope(|scope| [scope.nil(), scope.nil(), scope.nil(), scope.nil()]);
    let mut resolver_calls = 0_usize;
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    OwnedTermCohort::new(vec![
                        tuple,
                        cons,
                        OwnedTerm::portable_atom(ok.atom().clone()),
                        OwnedTerm::portable_nil(),
                    ])
                    .unwrap(),
                    |atom| {
                        resolver_calls += 1;
                        assert_eq!(&atom, ok.atom());
                        Ok::<_, Infallible>(ok.clone())
                    },
                    &mut outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap();

    assert_eq!(resolver_calls, 1);
    assert_eq!(commit.installed_values, outputs.len());
    assert_eq!(commit.report.exported_roots, 2);
    let policy_after = heap.observation();
    assert_eq!(policy_after.young_len, policy_before.young_len + 4);
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the tuple child remains the shared cons");
                    })
                    .unwrap()
                    .unwrap();
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the separately exported alias remains a cons");
            })
            .unwrap();
        scope
            .with_term_ref_pair(outputs[2], outputs[3], |atom, nil| {
                assert_eq!(atom.atom_registry_index(), Some(ok.index()));
                assert!(nil.is_nil());
            })
            .unwrap();
    });

    let first_backing = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let second_backing = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    assert!(matches!(
        OwnedTermCohort::new(vec![first_backing, second_backing]),
        Err(OwnedTermCohortRejection::MultipleFragmentBackings)
    ));

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let mut foreign_terms = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let foreign_first = foreign_terms.next().unwrap();
    let foreign_survivor = foreign_first.clone();
    let foreign_cohort =
        OwnedTermCohort::new(vec![foreign_first, foreign_terms.next().unwrap()]).unwrap();
    assert!(foreign_terms.next().is_none());
    let foreign_lifecycle_before = foreign_fragment_domain.lifecycle_snapshot();
    let existing_before_foreign = existing;
    let outputs_before_foreign = outputs;
    let policy_before_foreign = heap.observation();
    let mut rejected_outputs = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    let rejected_outputs_before = rejected_outputs;
    let failure = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    foreign_cohort,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("compound values do not resolve atoms")
                    },
                    &mut rejected_outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + outputs.len());
                        for root in existing.iter_mut().chain(outputs.iter_mut()) {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(existing, existing_before_foreign);
    assert_eq!(outputs, outputs_before_foreign);
    assert_eq!(rejected_outputs, rejected_outputs_before);
    assert_eq!(heap.observation(), policy_before_foreign);
    let foreign_lifecycle_rejected = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_rejected.admission_attempts,
        foreign_lifecycle_before.admission_attempts + 1
    );
    assert_eq!(
        foreign_lifecycle_rejected.admitted_candidates,
        foreign_lifecycle_before.admitted_candidates
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_registrations,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_rejected.retirements,
        foreign_lifecycle_before.retirements
    );

    let mut foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_output = foreign_destination.with_term_scope(|scope| scope.nil());
    foreign_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("compound values do not resolve atoms")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_output)
        })
        .unwrap();
    foreign_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(foreign_output, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
    let foreign_lifecycle_after = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_after.live_registrations + 1,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_after.retirements,
        foreign_lifecycle_before.retirements + 1
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn same_vm_owned_term_import_batch_commits_distinct_sources_once() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();

    let mut first_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let first_tuple = first_roots.next().unwrap();
    let first_cons = first_roots.next().unwrap();
    assert!(first_roots.next().is_none());
    let first_alias = first_tuple.clone();
    let first_survivor = first_tuple.clone();

    let mut second_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let second_tuple = second_roots.next().unwrap();
    let second_cons = second_roots.next().unwrap();
    assert!(second_roots.next().is_none());
    let destination_atom = AtomIndex::pack("batch_atom".parse().unwrap(), 233, 4);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let stale_existing = existing;
    let policy_before = heap.observation();
    let mut outputs = heap.with_term_scope(|scope| {
        [
            scope.nil(),
            scope.nil(),
            scope.nil(),
            scope.nil(),
            scope.nil(),
        ]
    });
    let mut guarded_batch = Some(vec![
        first_tuple,
        first_alias,
        second_tuple,
        OwnedTerm::portable_atom(destination_atom.atom().clone()),
        OwnedTerm::portable_nil(),
    ]);
    let mut resolver_calls = 0_usize;
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_guarded_owned_term_import_batch_install(
                    &lease,
                    &mut guarded_batch,
                    |atom| {
                        resolver_calls += 1;
                        assert_eq!(&atom, destination_atom.atom());
                        Ok::<_, Infallible>(destination_atom.clone())
                    },
                    &mut outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install_import_batch()
        })
        .unwrap();

    assert!(guarded_batch.is_none());
    assert_eq!(resolver_calls, 1);
    assert_eq!(commit.installed_values, outputs.len());
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(
        commit.report.replacement_old_binary_words,
        policy_before.bin_old_vheap
    );
    assert_eq!(outputs[0], outputs[1]);
    assert_ne!(outputs[0], outputs[2]);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[2], |first, second| {
                for tuple in [first, second] {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                    tuple
                        .with_tuple_element(0, |child| {
                            child
                                .with_cons(|head, tail| {
                                    assert_eq!(head.as_small(), Some(29));
                                    assert!(tail.is_nil());
                                })
                                .unwrap()
                                .expect("the imported tuple retains its cons child");
                        })
                        .unwrap()
                        .unwrap();
                }
            })
            .unwrap();
        scope
            .with_term_ref_pair(outputs[3], outputs[4], |atom, nil| {
                assert_eq!(atom.atom_registry_index(), Some(destination_atom.index()));
                assert!(nil.is_nil());
            })
            .unwrap();
    });
    drop((first_cons, second_cons));

    let mut survivor_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut survivor_slot = survivor_heap.with_term_scope(|scope| scope.nil());
    survivor_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    first_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut survivor_slot)
        })
        .unwrap();
    survivor_heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(survivor_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });

    let outputs_before_failure = outputs;
    let existing_before_failure = existing;
    let policy_before_failure = heap.observation();
    let mut inventory_ran = false;
    let resolution_failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_import_batch_install(
            &lease,
            vec![OwnedTerm::portable_atom(destination_atom.atom().clone())],
            |_| Err::<AtomIndex, _>("resolver refused"),
            &mut outputs[..1],
            |_admission| {
                inventory_ran = true;
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            },
        ) {
            Ok(_) => panic!("a failed atom resolver must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        resolution_failure,
        dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(
            OwnedTermImportBatchPreparationRejection::AtomResolution("resolver refused")
        )
    ));
    assert!(!inventory_ran);
    assert_eq!(outputs, outputs_before_failure);
    assert_eq!(existing, existing_before_failure);
    assert_eq!(heap.observation(), policy_before_failure);

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let foreign = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let foreign_survivor = foreign.clone();
    let mut rejected_output = outputs[0];
    let rejected_output_before = rejected_output;
    let foreign_failure = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_import_batch_install(
                    &lease,
                    vec![foreign],
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    core::slice::from_mut(&mut rejected_output),
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + outputs.len());
                        for root in existing.iter_mut().chain(outputs.iter_mut()) {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install_import_batch()
        })
        .unwrap_err();
    assert_eq!(
        foreign_failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(rejected_output, rejected_output_before);
    assert_eq!(outputs, outputs_before_failure);
    assert_eq!(existing, existing_before_failure);
    assert_eq!(heap.observation(), policy_before_failure);

    let mut foreign_heap = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_slot = foreign_heap.with_term_scope(|scope| scope.nil());
    foreign_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_slot)
        })
        .unwrap();
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn detached_selected_fragment_root_installs_only_the_reply_body() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");

    let detach_source = || {
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut roots = source.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        source
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_io_reply_fragment(&fragment_domain, &io_reply),
                    &mut roots,
                )
            })
            .unwrap();
        let batch = source
            .with_term_scope(|mut scope| {
                scope.detach_message_root_batch(&lease, roots[0], Some(roots[1]), &io_reply)
            })
            .unwrap();
        batch
            .io_reply_as()
            .expect("the exact local io reply is classified")
            .with_erly_parts(|_, _, ids| assert_eq!(ids, &[11, 13, 17]));
        source
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    let mut inventory = Rootset::with_capacity(roots.len());
                    for root in &mut roots {
                        admission.admit(*root).unwrap();
                        inventory.push(root);
                    }
                    Ok::<_, core::convert::Infallible>((
                        inventory,
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap();
        drop(source);
        batch
    };

    let (_, detached, shape, detach_report) = detach_source().into_selected_reply().unwrap();
    assert_eq!(shape, dreamvm_gc::ProcessDetachedIoReplyShape::Other);
    assert_eq!(detach_report.unwrap().copied_objects, 3);
    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_two_root_fragment(&fragment_domain),
                &mut existing,
            )
        })
        .unwrap();
    let stale_existing = existing;
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, core::convert::Infallible>(roots)
                })
                .unwrap();
            installer.install_prepared_detached_term(detached, &mut installed)
        })
        .unwrap();
    assert_ne!(existing, stale_existing);
    destination.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        scope
            .with_term_ref_pair(existing[0], existing[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the rewritten second root remains a cons");
            })
            .unwrap();
        scope
            .with_term_ref(installed, |reply| {
                reply
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(29));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .expect("the selected reply body remains a cons");
            })
            .unwrap();
    });

    let mailbox = detach_source().into_mailbox();
    let mut payload = destination.with_term_scope(|scope| scope.nil());
    let mut label = destination.with_term_scope(|scope| scope.nil());
    let stale_before_mailbox = existing;
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len() + 1);
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    admission.admit(installed).unwrap();
                    roots.push(&mut installed);
                    Ok::<_, core::convert::Infallible>(roots)
                })
                .unwrap();
            installer.install_prepared_mailbox_cohort(mailbox, &mut payload, Some(&mut label))
        })
        .unwrap();
    assert_ne!(existing, stale_before_mailbox);
    destination.with_term_scope(|mut scope| {
        for stale in stale_before_mailbox {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        scope
            .with_term_ref_pair(existing[0], existing[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the second destination root is rewritten");
            })
            .unwrap();
        scope
            .with_term_ref_pair(payload, label, |message, label| {
                assert_eq!(message.tuple_arity().unwrap(), Some(3));
                message
                    .with_tuple_element(0, |tag| {
                        assert_eq!(tag.atom_registry_index(), Some(io_reply.index()));
                    })
                    .unwrap()
                    .unwrap();
                message
                    .with_tuple_element(1, |reply_as| {
                        reply_as
                            .with_ordinary_ref(|reference| {
                                reference.with_erly_parts(|_, _, ids| {
                                    assert_eq!(ids, &[11, 13, 17]);
                                });
                            })
                            .unwrap()
                            .expect("ReplyAs remains an ordinary Ref");
                    })
                    .unwrap()
                    .unwrap();
                message
                    .with_tuple_element(2, |body| {
                        body.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(29));
                            assert!(tail.is_nil());
                        })
                        .unwrap()
                        .expect("reply body remains a cons");
                    })
                    .unwrap()
                    .unwrap();
                label
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(29));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .expect("live label remains the shared cons");
            })
            .unwrap();
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn detached_mailbox_cohort_installs_inline_and_mixed_roles_atomically() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");
    let label_atom = atom_registry::intern("mailbox_role_label");

    let mut all_inline_source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let (inline_payload, inline_label) = all_inline_source
        .with_term_scope(|scope| (scope.small(41).unwrap(), scope.atom(&label_atom).unwrap()));
    let lifecycle_before_inline = fragment_domain.lifecycle_snapshot();
    let all_inline = all_inline_source
        .with_term_scope(|mut scope| {
            scope.detach_message_root_batch(&lease, inline_payload, Some(inline_label), &io_reply)
        })
        .unwrap()
        .into_mailbox();
    assert_eq!(
        fragment_domain.lifecycle_snapshot(),
        lifecycle_before_inline
    );
    drop(all_inline_source);

    let mut all_inline_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let policy_before_inline = all_inline_destination.observation();
    let mut installed_payload = all_inline_destination.with_term_scope(|scope| scope.nil());
    let mut installed_label = all_inline_destination.with_term_scope(|scope| scope.nil());
    let inline_commit = all_inline_destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_mailbox_cohort(
                all_inline,
                &mut installed_payload,
                Some(&mut installed_label),
            )
        })
        .unwrap();
    assert_eq!(inline_commit.report.exported_roots, 0);
    assert_eq!(all_inline_destination.observation(), policy_before_inline);
    all_inline_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(installed_payload, installed_label, |payload, label| {
                assert_eq!(payload.as_small(), Some(41));
                assert_eq!(label.atom_registry_index(), Some(label_atom.index()));
            })
            .unwrap();
    });

    let detach_mixed = |compound_payload: bool| {
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut roots = source.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        source
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut roots,
                )
            })
            .unwrap();
        let inline = source.with_term_scope(|scope| scope.small(73).unwrap());
        let batch = source
            .with_term_scope(|mut scope| {
                let (payload, label) = if compound_payload {
                    (roots[0], inline)
                } else {
                    (inline, roots[1])
                };
                scope.detach_message_root_batch(&lease, payload, Some(label), &io_reply)
            })
            .unwrap();
        source
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    let mut inventory = Rootset::with_capacity(roots.len());
                    for root in &mut roots {
                        admission.admit(*root).unwrap();
                        inventory.push(root);
                    }
                    Ok::<_, core::convert::Infallible>((
                        inventory,
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap();
        drop(source);
        batch.into_mailbox()
    };

    for compound_payload in [true, false] {
        let cohort = detach_mixed(compound_payload);
        let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        destination
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut existing,
                )
            })
            .unwrap();
        let stale = existing;
        let mut payload = destination.with_term_scope(|scope| scope.nil());
        let mut label = destination.with_term_scope(|scope| scope.nil());
        let commit = destination
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, core::convert::Infallible>(roots)
                    })
                    .unwrap();
                installer.install_prepared_mailbox_cohort(cohort, &mut payload, Some(&mut label))
            })
            .unwrap();
        assert_eq!(commit.report.exported_roots, 1);
        assert_ne!(existing, stale);
        destination.with_term_scope(|mut scope| {
            for stale_root in stale {
                assert!(scope.with_term_ref(stale_root, |_| ()).is_err());
            }
            scope
                .with_term_ref_pair(payload, label, |payload, label| {
                    let (compound, inline) = if compound_payload {
                        (payload, label)
                    } else {
                        (label, payload)
                    };
                    assert_eq!(inline.as_small(), Some(73));
                    if compound_payload {
                        assert_eq!(compound.tuple_arity().unwrap(), Some(1));
                    } else {
                        compound
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the compound live label remains a cons");
                    }
                })
                .unwrap();
        });
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn detached_io_reply_inline_atom_preserves_exact_registry_identity() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");
    let ok = atom_registry::intern("ok");

    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut payload = source.with_term_scope(|scope| scope.nil());
    source
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_inline_io_reply_fragment(&fragment_domain, &io_reply, &ok),
                core::slice::from_mut(&mut payload),
            )
        })
        .unwrap();
    let detached = source
        .with_term_scope(|mut scope| {
            scope.detach_message_root_batch(&lease, payload, None, &io_reply)
        })
        .unwrap();
    detached
        .io_reply_as()
        .expect("the same-VM Internal ReplyAs is classified")
        .with_erly_parts(|_, _, ids| assert_eq!(ids, &[19, 23, 29]));
    source
        .collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Full, |admission| {
            let mut inventory = Rootset::with_capacity(1);
            admission.admit(payload).unwrap();
            inventory.push(&mut payload);
            Ok::<_, core::convert::Infallible>((inventory, ProcessRegionPostCollection::none()))
        })
        .unwrap();
    drop(source);
    let (_, detached_reply, shape, report) = detached.into_selected_reply().unwrap();
    assert_eq!(shape, dreamvm_gc::ProcessDetachedIoReplyShape::Other);
    assert_eq!(report.unwrap().copied_objects, 2);

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let policy_before = destination.observation();
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_detached_term(detached_reply, &mut installed)
        })
        .unwrap();
    assert_eq!(commit.report.exported_roots, 1);
    assert_eq!(destination.observation(), policy_before);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(installed, |reply| {
                assert_eq!(reply.atom_registry_index(), Some(ok.index()));
                assert_eq!(
                    atom_registry::resolve(reply.atom_registry_index().unwrap())
                        .unwrap()
                        .atom_index(),
                    &ok
                );
            })
            .unwrap();
    });
}
