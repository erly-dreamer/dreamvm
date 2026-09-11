//! Lexical source extraction shared by interpreter source guards.

fn erase(code: &mut [u8], start: usize, end: usize) {
    code[start..end].fill(b' ');
}

fn code_mask(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"//") {
            let end = bytes[index..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |offset| index + offset);
            erase(&mut code, index, end);
            index = end;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            let start = index;
            index += 2;
            let mut depth = 1usize;
            while index < bytes.len() && depth != 0 {
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
                    depth -= 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            erase(&mut code, start, index);
            continue;
        }

        let raw_prefix = if bytes[index] == b'r' {
            Some(index)
        } else if matches!(bytes[index], b'b' | b'c') && bytes.get(index + 1) == Some(&b'r') {
            Some(index + 1)
        } else {
            None
        };
        if let Some(raw_r) = raw_prefix.filter(|_| {
            index == 0 || !bytes[index - 1].is_ascii_alphanumeric() && bytes[index - 1] != b'_'
        }) {
            let mut quote = raw_r + 1;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                let hashes = quote - raw_r - 1;
                let delimiter = &bytes[raw_r + 1..quote];
                let mut end = quote + 1;
                while end < bytes.len() {
                    if bytes[end] == b'"' && bytes.get(end + 1..end + 1 + hashes) == Some(delimiter)
                    {
                        end += 1 + hashes;
                        break;
                    }
                    end += 1;
                }
                erase(&mut code, index, end);
                index = end;
                continue;
            }
        }

        let string_quote = if bytes[index] == b'"' {
            Some(index)
        } else if matches!(bytes[index], b'b' | b'c') && bytes.get(index + 1) == Some(&b'"') {
            Some(index + 1)
        } else {
            None
        };
        if let Some(quote) = string_quote {
            let start = index;
            index = quote + 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else {
                    index += 1;
                    if bytes[index - 1] == b'"' {
                        break;
                    }
                }
            }
            erase(&mut code, start, index);
            continue;
        }

        let char_quote = if bytes[index] == b'\'' {
            Some(index)
        } else if bytes[index] == b'b' && bytes.get(index + 1) == Some(&b'\'') {
            Some(index + 1)
        } else {
            None
        };
        if let Some(quote) = char_quote {
            let content = quote + 1;
            let close = if bytes.get(content) == Some(&b'\\') {
                (content + 2..bytes.len()).find(|candidate| bytes[*candidate] == b'\'')
            } else {
                source[content..]
                    .chars()
                    .next()
                    .map(|character| content + character.len_utf8())
                    .filter(|candidate| bytes.get(*candidate) == Some(&b'\''))
            };
            if let Some(close) = close {
                erase(&mut code, index, close + 1);
                index = close + 1;
                continue;
            }
        }
        index += 1;
    }
    code
}

pub(crate) fn code(source: &str) -> String {
    String::from_utf8(code_mask(source)).expect("lexical Rust source remains UTF-8")
}

fn find_code(source: &str, marker: &str) -> Option<usize> {
    code_mask(source)
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
}

pub(crate) fn item<'source>(source: &'source str, marker: &str) -> &'source str {
    let code = code_mask(source);
    let start = code
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = code[start..]
        .iter()
        .position(|byte| *byte == b'{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in code[body..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

pub(crate) fn items<'source>(source: &'source str, marker: &str) -> Vec<&'source str> {
    let mut found = Vec::new();
    let mut offset = 0usize;
    while let Some(relative) = find_code(&source[offset..], marker) {
        let start = offset + relative;
        let item = item(&source[start..], marker);
        offset = start + item.len();
        found.push(item);
    }
    found
}

pub(crate) fn has_immediate_prefix(source: &str, item: &str, expected: &str) -> bool {
    let start = item
        .as_ptr()
        .addr()
        .checked_sub(source.as_ptr().addr())
        .filter(|start| *start <= source.len())
        .expect("Rust item must be a slice of its source");
    if !source[..start].ends_with(expected) {
        return false;
    }
    let expected_start = start - expected.len();
    code_mask(&source[..start])[expected_start..] == code_mask(expected)
}

pub(crate) fn ordered(source: &str, markers: &[&str]) {
    let code = code(source).into_bytes();
    let mut cursor = 0usize;
    for marker in markers {
        let marker_code = code_mask(marker);
        let relative = source[cursor..]
            .match_indices(marker)
            .find_map(|(relative, _)| {
                let start = cursor + relative;
                (code[start..start + marker.len()] == marker_code).then_some(relative)
            })
            .unwrap_or_else(|| panic!("ordered Rust code marker missing: {marker}"));
        cursor += relative + marker.len();
    }
}

#[test]
fn extraction_ignores_comments_and_every_rust_string_form() {
    let source = r###"
// fn target() { unrelated(); }
const ORDINARY: &str = "fn target() { unrelated(); }";
const BYTE: &[u8] = b"fn target() { unrelated(); }";
const C: &CStr = c"fn target() { unrelated(); }";
const RAW: &str = r#"fn target() { unrelated(); }"#;
const BYTE_RAW: &[u8] = br#"fn target() { unrelated(); }"#;
const C_RAW: &CStr = cr#"fn target() { unrelated(); }"#;
/* fn target() { unrelated(); /* } */ } */
fn target<'source>(value: &'source str) {
    let _ = '{';
    let _ = b'}';
    let _ = value;
    required();
}
"###;
    let targets = items(source, "fn target");
    assert_eq!(targets.len(), 1);
    assert!(targets[0].contains("required();"));
    assert!(!targets[0].contains("unrelated();"));
}

#[test]
fn immediate_prefix_binds_the_attribute_to_the_selected_item() {
    let source = r###"
// #[cfg(feature = "selected")]
const DECOY: &str = "fn target() {}";
const RAW_DECOY: &str = r#"#[cfg(feature = "selected")]
fn target<'ghost>() {}"#;
#[cfg(feature = "selected")]
fn target<'source>(value: &'source str) { let _ = value; }
"###;
    let target = item(source, "fn target");
    assert!(has_immediate_prefix(
        source,
        target,
        "#[cfg(feature = \"selected\")]\n"
    ));

    let commented = "// #[cfg(feature = \"selected\")]\nfn target<'a>(_: &'a str) {}";
    let target = item(commented, "fn target");
    assert!(!has_immediate_prefix(
        commented,
        target,
        "#[cfg(feature = \"selected\")]\n"
    ));

    let wrong = "#[cfg(feature = \"rejected\")]\nfn target<'a>(_: &'a str) {}";
    let target = item(wrong, "fn target");
    assert!(!has_immediate_prefix(
        wrong,
        target,
        "#[cfg(feature = \"selected\")]\n"
    ));
}

#[test]
fn ordered_markers_ignore_comment_and_literal_decoys() {
    let decoys = r###"
first();
// second();
const DECOY: &str = r#"second();"#;
third();
"###;
    assert!(
        std::panic::catch_unwind(|| ordered(decoys, &["first();", "second();", "third();"]))
            .is_err()
    );

    ordered(
        "first(); second(); third();",
        &["first();", "second();", "third();"],
    );
}
