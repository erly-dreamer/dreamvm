//! Lexical Rust source handling shared by term source guards.

use std::sync::OnceLock;

pub(crate) struct ProfiledSource {
    raw: String,
    production: OnceLock<String>,
}

impl ProfiledSource {
    pub(crate) fn new(raw: String) -> Self {
        Self {
            raw,
            production: OnceLock::new(),
        }
    }

    pub(crate) fn raw(&self) -> &str {
        &self.raw
    }

    pub(crate) fn production_if_any(&self, needles: &[&str]) -> Option<&str> {
        needles
            .iter()
            .any(|needle| self.raw.contains(needle))
            .then(|| {
                self.production
                    .get_or_init(|| production_code(&self.raw))
                    .as_str()
            })
    }
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CfgTruth {
    False,
    True,
    Unknown,
}

impl CfgTruth {
    fn not(self) -> Self {
        match self {
            Self::False => Self::True,
            Self::True => Self::False,
            Self::Unknown => Self::Unknown,
        }
    }
}

fn combine_all(truths: impl IntoIterator<Item = CfgTruth>) -> CfgTruth {
    let mut unknown = false;
    for truth in truths {
        match truth {
            CfgTruth::False => return CfgTruth::False,
            CfgTruth::Unknown => unknown = true,
            CfgTruth::True => {}
        }
    }
    if unknown {
        CfgTruth::Unknown
    } else {
        CfgTruth::True
    }
}

fn combine_any(truths: impl IntoIterator<Item = CfgTruth>) -> CfgTruth {
    let mut unknown = false;
    for truth in truths {
        match truth {
            CfgTruth::True => return CfgTruth::True,
            CfgTruth::Unknown => unknown = true,
            CfgTruth::False => {}
        }
    }
    if unknown {
        CfgTruth::Unknown
    } else {
        CfgTruth::False
    }
}

fn nested_meta(meta: &syn::MetaList) -> Option<Vec<syn::Meta>> {
    use syn::parse::Parser;

    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
        .parse2(meta.tokens.clone())
        .ok()
        .map(|nested| nested.into_iter().collect())
}

fn cfg_meta_truth(meta: &syn::Meta) -> CfgTruth {
    match meta {
        syn::Meta::Path(path) if path.is_ident("test") => CfgTruth::False,
        syn::Meta::Path(_) | syn::Meta::NameValue(_) => CfgTruth::Unknown,
        syn::Meta::List(list) if list.path.is_ident("all") => nested_meta(list)
            .map(|nested| combine_all(nested.iter().map(cfg_meta_truth)))
            .unwrap_or(CfgTruth::Unknown),
        syn::Meta::List(list) if list.path.is_ident("any") => nested_meta(list)
            .map(|nested| combine_any(nested.iter().map(cfg_meta_truth)))
            .unwrap_or(CfgTruth::Unknown),
        syn::Meta::List(list) if list.path.is_ident("not") => nested_meta(list)
            .and_then(|nested| (nested.len() == 1).then(|| cfg_meta_truth(&nested[0]).not()))
            .unwrap_or(CfgTruth::Unknown),
        syn::Meta::List(_) => CfgTruth::Unknown,
    }
}

fn attribute_truth(attribute: &syn::Attribute) -> CfgTruth {
    if attribute.path().is_ident("cfg") {
        return attribute
            .parse_args::<syn::Meta>()
            .map(|meta| cfg_meta_truth(&meta))
            .unwrap_or(CfgTruth::Unknown);
    }
    if !attribute.path().is_ident("cfg_attr") {
        return CfgTruth::True;
    }

    let Some(mut nested) = (match &attribute.meta {
        syn::Meta::List(list) => nested_meta(list),
        _ => None,
    }) else {
        return CfgTruth::Unknown;
    };
    if nested.is_empty() {
        return CfgTruth::Unknown;
    }
    let condition = cfg_meta_truth(&nested.remove(0));
    let applied = combine_all(
        nested
            .iter()
            .filter(|meta| meta.path().is_ident("cfg"))
            .map(|meta| match meta {
                syn::Meta::List(list) => nested_meta(list)
                    .and_then(|cfg| (cfg.len() == 1).then(|| cfg_meta_truth(&cfg[0])))
                    .unwrap_or(CfgTruth::Unknown),
                _ => CfgTruth::Unknown,
            }),
    );
    match condition {
        CfgTruth::False => CfgTruth::True,
        CfgTruth::True => applied,
        CfgTruth::Unknown if applied == CfgTruth::True => CfgTruth::True,
        CfgTruth::Unknown => CfgTruth::Unknown,
    }
}

fn item_attributes(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attributes(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attributes(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn foreign_item_attributes(item: &syn::ForeignItem) -> &[syn::Attribute] {
    match item {
        syn::ForeignItem::Fn(item) => &item.attrs,
        syn::ForeignItem::Static(item) => &item.attrs,
        syn::ForeignItem::Type(item) => &item.attrs,
        syn::ForeignItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn expression_attributes(expression: &syn::Expr) -> &[syn::Attribute] {
    match expression {
        syn::Expr::Array(expression) => &expression.attrs,
        syn::Expr::Assign(expression) => &expression.attrs,
        syn::Expr::Async(expression) => &expression.attrs,
        syn::Expr::Await(expression) => &expression.attrs,
        syn::Expr::Binary(expression) => &expression.attrs,
        syn::Expr::Block(expression) => &expression.attrs,
        syn::Expr::Break(expression) => &expression.attrs,
        syn::Expr::Call(expression) => &expression.attrs,
        syn::Expr::Cast(expression) => &expression.attrs,
        syn::Expr::Closure(expression) => &expression.attrs,
        syn::Expr::Const(expression) => &expression.attrs,
        syn::Expr::Continue(expression) => &expression.attrs,
        syn::Expr::Field(expression) => &expression.attrs,
        syn::Expr::ForLoop(expression) => &expression.attrs,
        syn::Expr::Group(expression) => &expression.attrs,
        syn::Expr::If(expression) => &expression.attrs,
        syn::Expr::Index(expression) => &expression.attrs,
        syn::Expr::Infer(expression) => &expression.attrs,
        syn::Expr::Let(expression) => &expression.attrs,
        syn::Expr::Lit(expression) => &expression.attrs,
        syn::Expr::Loop(expression) => &expression.attrs,
        syn::Expr::Macro(expression) => &expression.attrs,
        syn::Expr::Match(expression) => &expression.attrs,
        syn::Expr::MethodCall(expression) => &expression.attrs,
        syn::Expr::Paren(expression) => &expression.attrs,
        syn::Expr::Path(expression) => &expression.attrs,
        syn::Expr::Range(expression) => &expression.attrs,
        syn::Expr::RawAddr(expression) => &expression.attrs,
        syn::Expr::Reference(expression) => &expression.attrs,
        syn::Expr::Repeat(expression) => &expression.attrs,
        syn::Expr::Return(expression) => &expression.attrs,
        syn::Expr::Struct(expression) => &expression.attrs,
        syn::Expr::Try(expression) => &expression.attrs,
        syn::Expr::TryBlock(expression) => &expression.attrs,
        syn::Expr::Tuple(expression) => &expression.attrs,
        syn::Expr::Unary(expression) => &expression.attrs,
        syn::Expr::Unsafe(expression) => &expression.attrs,
        syn::Expr::While(expression) => &expression.attrs,
        syn::Expr::Yield(expression) => &expression.attrs,
        _ => &[],
    }
}

struct TestProfileNodes {
    line_offsets: Vec<usize>,
    excluded: Vec<(usize, usize)>,
}

impl TestProfileNodes {
    fn new(source: &str) -> Self {
        let mut line_offsets = vec![0];
        line_offsets.extend(
            source
                .bytes()
                .enumerate()
                .filter_map(|(index, byte)| (byte == b'\n').then_some(index + 1)),
        );
        Self {
            line_offsets,
            excluded: Vec::new(),
        }
    }

    fn offset(&self, position: proc_macro2::LineColumn) -> usize {
        self.line_offsets
            .get(position.line.saturating_sub(1))
            .copied()
            .and_then(|line| line.checked_add(position.column))
            .expect("parsed Rust span remains inside its source")
    }

    fn exclude(&mut self, attributes: &[syn::Attribute], span: proc_macro2::Span) -> bool {
        if attributes.is_empty()
            || combine_all(attributes.iter().map(attribute_truth)) != CfgTruth::False
        {
            return false;
        }
        use syn::spanned::Spanned;

        let start = self.offset(attributes[0].span().start());
        let end = self.offset(span.end());
        assert!(start < end, "excluded Rust node must have a concrete span");
        self.excluded.push((start, end));
        true
    }
}

impl<'ast> syn::visit::Visit<'ast> for TestProfileNodes {
    fn visit_item(&mut self, node: &'ast syn::Item) {
        use syn::spanned::Spanned;

        if !self.exclude(item_attributes(node), node.span()) {
            syn::visit::visit_item(self, node);
        }
    }

    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        use syn::spanned::Spanned;

        if !self.exclude(impl_item_attributes(node), node.span()) {
            syn::visit::visit_impl_item(self, node);
        }
    }

    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        use syn::spanned::Spanned;

        if !self.exclude(trait_item_attributes(node), node.span()) {
            syn::visit::visit_trait_item(self, node);
        }
    }

    fn visit_foreign_item(&mut self, node: &'ast syn::ForeignItem) {
        use syn::spanned::Spanned;

        if !self.exclude(foreign_item_attributes(node), node.span()) {
            syn::visit::visit_foreign_item(self, node);
        }
    }

    fn visit_field(&mut self, node: &'ast syn::Field) {
        use syn::spanned::Spanned;

        if !self.exclude(&node.attrs, node.span()) {
            syn::visit::visit_field(self, node);
        }
    }

    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        use syn::spanned::Spanned;

        if !self.exclude(&node.attrs, node.span()) {
            syn::visit::visit_variant(self, node);
        }
    }

    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        use syn::spanned::Spanned;

        if !self.exclude(&node.attrs, node.span()) {
            syn::visit::visit_arm(self, node);
        }
    }

    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        use syn::spanned::Spanned;

        let attributes = match node {
            syn::Stmt::Local(local) => &local.attrs,
            syn::Stmt::Item(_) => {
                syn::visit::visit_stmt(self, node);
                return;
            }
            syn::Stmt::Expr(expression, _) => expression_attributes(expression),
            syn::Stmt::Macro(statement) => &statement.attrs,
        };
        if !self.exclude(attributes, node.span()) {
            syn::visit::visit_stmt(self, node);
        }
    }
}

pub(crate) fn production_code(source: &str) -> String {
    use syn::visit::Visit;

    let mut production = code(source).into_bytes();
    let syntax = syn::parse_file(source).expect("source guard input must parse as Rust");
    let mut profile = TestProfileNodes::new(source);
    profile.visit_file(&syntax);
    profile.excluded.sort_unstable();
    for (start, end) in profile.excluded {
        production[start..end].fill(b' ');
    }
    String::from_utf8(production).expect("production Rust source remains UTF-8")
}

pub(crate) fn names_identifier(source: &str, names: &[&str]) -> bool {
    let code = code(source);
    let bytes = code.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let start = index;
            index += 1;
            while bytes
                .get(index)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            {
                index += 1;
            }
            let lifetime = start != 0 && bytes[start - 1] == b'\'';
            if !lifetime && names.contains(&&code[start..index]) {
                return true;
            }
        } else {
            index += 1;
        }
    }
    false
}

#[test]
fn lexical_helpers_ignore_literals_comments_and_preserve_later_production() {
    let source = r###"
        // fn target() { decoy(); }
        /* fn target() { decoy(); /* } */ } */
        const NORMAL: &str = "fn target() { MagicRef }";
        const BYTE: &[u8] = b"fn target() { MagicRef }";
        const C_STRING: &CStr = c"fn target() { MagicRef }";
        const RAW: &str = r#"fn target() { MagicRef }"#;
        const RAW_BYTE: &[u8] = br#"fn target() { MagicRef }"#;
        const RAW_C: &CStr = cr#"fn target() { MagicRef }"#;
        #[cfg(test)]
        mod tests { fn hidden() { MagicRef::new(); } }
        #[cfg(test)]
        mod external_tests;
        fn target<'source>(value: &'source str) {
            let _ = '{';
            let _ = b'}';
            required(value);
        }
        struct MagicPayload;
    "###;
    let production = production_code(source);
    let target = item(&production, "fn target");
    assert!(target.contains("required(value)"));
    assert!(!target.contains("decoy()"));
    assert!(!production.contains("MagicRef::new"));
    assert!(!production.contains("external_tests"));
    assert!(names_identifier(&production, &["MagicPayload", "MagicRef"]));
}

#[test]
fn production_filter_removes_test_nodes_at_every_rust_position() {
    let source = r#"
        #[derive(MagicRef)]
        #[cfg(test)]
        pub(crate) fn hidden_item() { MagicRef::new(); }
        #[cfg(all(feature = "selected", any(test, all(test, unix))))]
        unsafe impl Hidden for Visible {}
        #[cfg(test)]
        use crate::MagicPayload;
        #[cfg_attr(not(test), cfg(test))]
        const HIDDEN_CFG_ATTR: MagicRef = unreachable!();
        #[cfg_attr(test, cfg(test))]
        const RETAINED_CFG_ATTR: u8 = 1;

        macro_rules! retained_macro {
            () => { #[cfg(test)] MacroTokenMagicRef };
        }

        struct Visible {
            #[cfg(not(test))]
            retained: MagicPayload,
            #[cfg(test)]
            pub hidden_field: MagicRef,
            later: u8,
        }

        enum Choice {
            #[cfg(not(not(test)))]
            Hidden(MagicRef),
            Retained,
        }

        fn retained_statement() {
            #[cfg(any(test, all(test, feature = "selected")))]
            let hidden_statement: MagicRef = unreachable!();
            #[cfg(test)]
            let hidden_comparison: MagicRef = left < right;
            #[cfg(test)]
            if predicate {
                hidden_then();
            } else {
                hidden_else();
            }
            #[cfg(test)]
            { hidden_block() }.map(hidden_suffix);
            later();
        }

        fn later_production() { required(); }
    "#;
    let production = production_code(source);
    for hidden in [
        "hidden_item",
        "unsafe impl Hidden",
        "use crate::MagicPayload",
        "hidden_field",
        "Hidden(MagicRef)",
        "hidden_statement",
        "hidden_comparison",
        "hidden_then",
        "hidden_else",
        "hidden_block",
        "hidden_suffix",
        "HIDDEN_CFG_ATTR",
    ] {
        assert!(
            !production.contains(hidden),
            "test-only node remained visible: {hidden}"
        );
    }
    for retained in [
        "retained: MagicPayload",
        "later: u8",
        "Retained",
        "RETAINED_CFG_ATTR",
        "MacroTokenMagicRef",
        "later();",
        "fn later_production",
        "required();",
    ] {
        assert!(
            production.contains(retained),
            "production node was erased: {retained}"
        );
    }
}
