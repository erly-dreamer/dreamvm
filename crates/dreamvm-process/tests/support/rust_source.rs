//! Lexical Rust source extraction shared by process source guards.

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

pub(crate) fn code(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let mut index = 0usize;
    while index < bytes.len() {
        let next = bytes.get(index + 1).copied();
        if bytes[index] == b'/' && next == Some(b'/') {
            let end = bytes[index..]
                .iter()
                .position(|byte| *byte == b'\n')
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
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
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

pub(crate) fn item(source: &str, marker: &str) -> String {
    let code = code(source);
    let start = code
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = code[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in code.as_bytes()[body..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return code[start..=body + offset].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

pub(crate) fn has_immediate_prefix(source: &str, marker: &str, expected: &str) -> bool {
    let lexical = code(source);
    let start = lexical
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    source[..start].ends_with(expected)
}

#[test]
fn lexical_item_ignores_comments_literals_and_lifetimes() {
    let source = r###"
        // fn target() { decoy(); }
        /* fn target() { decoy(); /* } */ } */
        const NORMAL: &str = "fn target() { decoy(); }";
        const BYTE: &[u8] = b"fn target() { decoy(); }";
        const C_STRING: &CStr = c"fn target() { decoy(); }";
        const RAW: &str = r#"fn target() { decoy(); }"#;
        const RAW_BYTE: &[u8] = br#"fn target() { decoy(); }"#;
        const RAW_C: &CStr = cr#"fn target() { decoy(); }"#;
        fn target<'source>(value: &'source str) {
            let _ = '{';
            let _ = b'}';
            required(value);
        }
    "###;
    let target = item(source, "fn target");
    assert!(target.contains("required(value)"));
    assert!(!target.contains("decoy()"));
}

#[test]
fn immediate_prefix_binds_the_real_attribute_to_the_real_item() {
    let source = r###"
        // #[cfg(feature = "selected")]
        const DECOY: &str = r#"#[cfg(feature = "selected")]
fn target<'ghost>() {}"#;
        #[cfg(feature = "selected")]
        fn target<'source>(value: &'source str) { let _ = value; }
    "###;
    assert!(has_immediate_prefix(
        source,
        "fn target<'source>",
        "#[cfg(feature = \"selected\")]\n        "
    ));
    assert!(!has_immediate_prefix(
        source,
        "fn target<'source>",
        "#[cfg(feature = \"rejected\")]\n        "
    ));
}
