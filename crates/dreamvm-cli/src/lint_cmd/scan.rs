//! The Tier-A syn scanner: parse a native `.rs` and walk it for the footgun
//! shapes the catalog's `Tier::A` lints name (E6, `docs/reference/native-lints.md`).
//!
//! The scan is deliberately syntactic and scope-anchored. A lint fires only
//! when a distinctive call/macro/literal appears inside the scope its footgun
//! lives in -- a `Drop` impl, a fiber closure, a loop, an `async`/`#[bif]` body.
//! The compound condition (distinctive symbol AND anchoring scope) is what keeps
//! the false-positive rate near zero, per the doc's warn-by-default discipline.
//! Rules that would need type information to stay quiet are NOT here; they are
//! cataloged as `Tier::B` (see `catalog.rs`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

/// One lint hit at a source location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The catalog ID, e.g. `"DVM-L010"`.
    pub lint_id: &'static str,
    /// The file the hit is in.
    pub file: PathBuf,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub col: usize,
    /// The specific symbol that tripped the rule (the finding detail).
    pub message: String,
}

/// Parse `src` and return every Tier-A finding, with item-level
/// `#[allow(dreamvm::lNNN)]` suppressions already applied.
///
/// A parse failure is surfaced to the caller (the scanner is only as good as
/// `syn`'s parse; a file it cannot parse is reported, not silently dropped).
pub fn scan_file(path: &Path, src: &str) -> Result<Vec<Finding>, syn::Error> {
    scan_source(path, src, file_module_path(path))
}

/// [`scan_file`] for a file whose module path within its crate is `file_module`.
fn scan_source(
    path: &Path,
    src: &str,
    file_module: Vec<String>,
) -> Result<Vec<Finding>, syn::Error> {
    let file = syn::parse_file(src)?;

    // Pass 1: within-file name sets the rules key off (thread-local statics,
    // eval-backed `#[import]` fns). Resolving these across files is a Tier-B
    // concern; within one file a syntactic collect is exact.
    let mut names = NameCollector::new(file_module.clone());
    names.visit_file(&file);

    // Pass 2: the findings walk.
    let mut scanner = Scanner::new(path, names, file_module);
    scanner.visit_file(&file);

    if !scanner.findings.is_empty() && src.contains("dreamvm-allow(") {
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        let src = file.shebang.as_ref().map_or(src, |line| &src[line.len()..]);
        let suppressions = comment_suppressions(src);
        scanner.findings.retain(|f| {
            !suppressions.get(&f.line).is_some_and(|token| {
                *token == "all" || *token == super::catalog::suppress_token(f.lint_id)
            })
        });
    }

    scanner
        .findings
        .sort_by(|a, b| (a.line, a.col, a.lint_id).cmp(&(b.line, b.col, b.lint_id)));
    Ok(scanner.findings)
}

/// Skip Rust literals, including raw and multiline strings in macro arguments.
fn literal_ranges(tokens: proc_macro2::TokenStream, ranges: &mut Vec<std::ops::Range<usize>>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => literal_ranges(group.stream(), ranges),
            TokenTree::Literal(literal) => ranges.push(literal.span().byte_range()),
            _ => {}
        }
    }
}

fn comment_suppressions(src: &str) -> HashMap<usize, String> {
    let mut ranges = Vec::new();
    if let Ok(tokens) = src.parse() {
        literal_ranges(tokens, &mut ranges);
    }
    let mut literals = ranges.into_iter().peekable();
    let mut suppressions = HashMap::new();
    let mut block_depth = 0;
    let mut line_start = 0;
    for (line_index, line) in src.split_inclusive('\n').enumerate() {
        let mut offset = 0;
        while offset < line.len() {
            let position = line_start + offset;
            while literals.peek().is_some_and(|range| range.end <= position) {
                literals.next();
            }
            if let Some(range) = literals.peek().filter(|range| range.contains(&position)) {
                offset = range.end - line_start;
                continue;
            }

            match line.as_bytes()[offset..] {
                [b'/', b'*', ..] => {
                    block_depth += 1;
                    offset += 2;
                }
                [b'*', b'/', ..] if block_depth > 0 => {
                    block_depth -= 1;
                    offset += 2;
                }
                [b'/', b'/', ..] if block_depth == 0 => {
                    if let Some((token, _)) = line[offset + 2..]
                        .trim_start()
                        .strip_prefix("dreamvm-allow(")
                        .and_then(|rest| rest.split_once(')'))
                    {
                        suppressions.insert(line_index + 1, token.trim().to_ascii_lowercase());
                    }
                    break;
                }
                _ => offset += 1,
            }
        }
        line_start += line.len();
    }
    suppressions
}

/// The module path a source file has inside its crate (`crate/src/worker.rs` is `worker`,
/// `src/a/mod.rs` is `a`, `src/lib.rs` and `src/bin/tool.rs` are the crate root). Only a file
/// under the `src` directory of a crate with a `Cargo.toml` has a known place; any other file
/// is its own root.
fn file_module_path(path: &Path) -> Vec<String> {
    let components: Vec<_> = path.components().collect();
    let Some(src) = components.iter().rposition(|c| c.as_os_str() == "src") else {
        return Vec::new();
    };
    let crate_dir: PathBuf = components[..src].iter().collect();
    if !crate_dir.join("Cargo.toml").is_file() {
        return Vec::new();
    }
    let parts: Vec<String> = components[src + 1..]
        .iter()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    source_module_path(&parts)
}

/// The module path of the file at `parts` (path components below a crate's `src`).
fn source_module_path(parts: &[String]) -> Vec<String> {
    // `src/bin/NAME.rs` and `src/bin/NAME/main.rs` are crate roots of their own.
    let parts = match parts {
        [bin, rest @ ..] if bin == "bin" => rest.get(1..).unwrap_or_default(),
        _ => parts,
    };
    let mut module: Vec<String> = parts
        .iter()
        .map(|part| part.strip_suffix(".rs").unwrap_or(part).to_owned())
        .collect();
    match module.last().map(String::as_str) {
        Some("mod") => {
            module.pop();
        }
        Some("lib" | "main") if module.len() == 1 => {
            module.pop();
        }
        _ => {}
    }
    module
}

// ---------------------------------------------------------------------------
// Pass 1: within-file name collection
// ---------------------------------------------------------------------------

struct NameCollector {
    /// Static names declared in a `thread_local! { .. }` block (L002).
    thread_locals: HashSet<String>,
    /// The absolute module path and name of each eval-backed `#[import]` (no `inline`)
    /// declaration (L032), so a call resolves to the declaration it names rather than to any
    /// function of the same name.
    imports: HashSet<Vec<String>>,
    /// The module path of the declaration being collected: the file's own module, then the
    /// enclosing inline `mod`s.
    mods: Vec<String>,
}

impl NameCollector {
    fn new(file_module: Vec<String>) -> Self {
        Self {
            thread_locals: HashSet::new(),
            imports: HashSet::new(),
            mods: file_module,
        }
    }

    fn add_import(&mut self, name: String) {
        let mut path = self.mods.clone();
        path.push(name);
        self.imports.insert(path);
    }
}

impl<'ast> Visit<'ast> for NameCollector {
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if is_thread_local_macro(&m.path) {
            // `static NAME: T = ..;` -- grab the ident after each `static`.
            let mut want_name = false;
            for tt in m.tokens.clone() {
                match tt {
                    TokenTree::Ident(id) if id == "static" => want_name = true,
                    TokenTree::Ident(id) if want_name => {
                        self.thread_locals.insert(id.to_string());
                        want_name = false;
                    }
                    _ => want_name = false,
                }
            }
        }
        visit::visit_macro(self, m);
    }

    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        if is_eval_import(&i.attrs) {
            self.add_import(i.sig.ident.to_string());
        }
        visit::visit_item_fn(self, i);
    }

    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        self.mods.push(i.ident.to_string());
        visit::visit_item_mod(self, i);
        self.mods.pop();
    }

    /// `#[beam_module]` declarations are body-less (`fn f(..) -> T;`), which
    /// syn parses as `Item::Verbatim` rather than `ItemFn`.
    fn visit_item(&mut self, i: &'ast syn::Item) {
        if let syn::Item::Verbatim(tokens) = i
            && let Ok(decl) = syn::parse2::<syn::ForeignItemFn>(tokens.clone())
            && is_eval_import(&decl.attrs)
        {
            self.add_import(decl.sig.ident.to_string());
        }
        visit::visit_item(self, i);
    }
}

/// True for `#[import]` / `#[import(..)]` WITHOUT `inline` -- the eval-backed
/// isolated call. `#[import(process)]` (runs as the calling process) is not the smell.
fn is_eval_import(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        let is_import = a
            .path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "import");
        if !is_import {
            return false;
        }
        // Reject the `process` mode: scan the attribute tokens for the ident.
        !attr_tokens_contain_ident(a, "process")
    })
}

fn attr_tokens_contain_ident(attr: &syn::Attribute, want: &str) -> bool {
    if let syn::Meta::List(list) = &attr.meta {
        list.tokens
            .clone()
            .into_iter()
            .any(|tt| matches!(tt, TokenTree::Ident(id) if id == want))
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Pass 2: the findings scanner
// ---------------------------------------------------------------------------

/// What a name declared in a module or block stands for, as far as the lints look.
enum Binding {
    /// A `mod` or `trait` declared here: the name is a local item, not a library one.
    Item,
    /// A `use` import, with the path it names as written. `external` marks a leading `::`,
    /// which names a crate rather than anything declared in this file.
    Use { path: Vec<String>, external: bool },
}

/// The names one module or block declares directly, for resolving the paths used inside it.
struct Scope {
    /// The module the scope's items live in (a block belongs to its enclosing module).
    module: Vec<String>,
    is_module: bool,
    /// The module has `use super::*`, so its parent's names are visible in it.
    glob_super: bool,
    names: HashMap<String, Binding>,
}

impl Scope {
    fn new<'a>(
        module: Vec<String>,
        is_module: bool,
        items: impl IntoIterator<Item = &'a syn::Item>,
    ) -> Self {
        let mut scope = Scope {
            module,
            is_module,
            glob_super: false,
            names: HashMap::new(),
        };
        for item in items {
            match item {
                syn::Item::Mod(m) => {
                    scope.names.insert(m.ident.to_string(), Binding::Item);
                }
                syn::Item::Trait(t) => {
                    scope.names.insert(t.ident.to_string(), Binding::Item);
                }
                syn::Item::Use(u) => {
                    scope.bind_use(&u.tree, &mut Vec::new(), u.leading_colon.is_some())
                }
                _ => {}
            }
        }
        scope
    }

    fn bind_use(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>, external: bool) {
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.bind_use(&p.tree, prefix, external);
                prefix.pop();
            }
            syn::UseTree::Name(n) if n.ident == "self" => {
                if let Some(name) = prefix.last() {
                    self.names.insert(
                        name.clone(),
                        Binding::Use {
                            path: prefix.clone(),
                            external,
                        },
                    );
                }
            }
            syn::UseTree::Name(n) => {
                let mut path = prefix.clone();
                path.push(n.ident.to_string());
                self.names
                    .insert(n.ident.to_string(), Binding::Use { path, external });
            }
            syn::UseTree::Rename(r) if r.rename != "_" => {
                let mut path = prefix.clone();
                if r.ident != "self" {
                    path.push(r.ident.to_string());
                }
                self.names
                    .insert(r.rename.to_string(), Binding::Use { path, external });
            }
            syn::UseTree::Rename(_) => {}
            syn::UseTree::Glob(_) => self.glob_super |= prefix.as_slice() == ["super"],
            syn::UseTree::Group(g) => {
                for item in &g.items {
                    self.bind_use(item, prefix, external);
                }
            }
        }
    }
}

struct Scanner {
    path: PathBuf,
    findings: Vec<Finding>,
    names: NameCollector,
    // Scope depth counters (nesting-safe): a rule fires when its anchor is > 0.
    in_drop_impl: u32,
    in_fiber: u32,
    in_process: u32,
    in_loop: u32,
    in_async_fn: u32,
    in_bif_fn: u32,
    /// The module (then blocks) enclosing the node being visited, innermost last. A name
    /// resolves through the innermost scope that declares it, and a module is a boundary.
    scopes: Vec<Scope>,
    /// The module path of the file itself, the root of `scopes`.
    file_module: Vec<String>,
    // Stack of suppression frames: each item that carries `#[allow(dreamvm::..)]`
    // pushes the lowercase tokens (`"l010"`, or `"all"`) for its whole subtree.
    suppressed: Vec<HashSet<String>>,
}

impl Scanner {
    fn new(path: &Path, names: NameCollector, file_module: Vec<String>) -> Self {
        Scanner {
            path: path.to_path_buf(),
            findings: Vec::new(),
            names,
            in_drop_impl: 0,
            in_fiber: 0,
            in_process: 0,
            in_loop: 0,
            in_async_fn: 0,
            in_bif_fn: 0,
            scopes: Vec::new(),
            file_module,
            suppressed: Vec::new(),
        }
    }

    /// The module the visited node is in.
    fn module(&self) -> &[String] {
        self.scopes
            .last()
            .map_or(self.file_module.as_slice(), |scope| scope.module.as_slice())
    }

    /// The visible declaration of `name`, with the index of the scope that declares it.
    fn binding(&self, name: &str) -> Option<(&Binding, usize)> {
        for (at, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(binding) = scope.names.get(name) {
                return Some((binding, at));
            }
            if scope.is_module && !scope.glob_super {
                return None;
            }
        }
        None
    }

    /// The library path a `use` declared in scope `at` names, or `None` when it names a local
    /// item. A leading `::` names a crate; `super::` is followed to the parent module's own
    /// binding, so `use super::process` under the parent's `use std::process` is `std::process`.
    fn import_path(&self, at: usize, path: &[String], external: bool) -> Option<Vec<String>> {
        match path.first().map(String::as_str)? {
            _ if external => Some(path.to_vec()),
            "crate" | "self" => None,
            "super" => self.super_path(at, path),
            _ => Some(path.to_vec()),
        }
    }

    /// The library path of `path` (which starts with `super`), written in scope `at`. The name
    /// after the `super`s must be one the ancestor module imports; anything else it declares
    /// (or takes through a glob) is a local item. `None` too above this file's inline modules.
    fn super_path(&self, at: usize, path: &[String]) -> Option<Vec<String>> {
        let mut module_scope = (0..=at).rev().find(|&i| self.scopes[i].is_module)?;
        let supers = path.iter().take_while(|s| *s == "super").count();
        for _ in 0..supers {
            module_scope = (0..module_scope)
                .rev()
                .find(|&i| self.scopes[i].is_module)?;
        }
        let (name, rest) = path[supers..].split_first()?;
        let Binding::Use {
            path: imported,
            external,
        } = self.scopes[module_scope].names.get(name)?
        else {
            return None;
        };
        let mut full = self.import_path(module_scope, imported, *external)?;
        full.extend(rest.iter().cloned());
        Some(full)
    }

    /// `path` rewritten to the library path it names, or `None` when a visible local item or a
    /// non-library import owns its first segment (`crate::` and `self::` paths are local too,
    /// and `super::` ones unless the parent module imports the name from a library). A leading
    /// `::` names a crate. An unimported `process`, `ops` or `Drop` is taken as the standard
    /// library's.
    fn library_path(&self, path: &syn::Path) -> Option<Vec<String>> {
        let segs = path_segments(path);
        if path.leading_colon.is_some() {
            return Some(segs);
        }
        let first = segs.first()?.as_str();
        match first {
            "crate" | "self" => return None,
            "super" => return self.super_path(self.scopes.len().checked_sub(1)?, &segs),
            _ => {}
        }
        // A `use` import stands for the first segment; otherwise a prefix may precede it.
        let (mut full, skip) = match (self.binding(first), first) {
            (Some((Binding::Item, _)), _) => return None,
            (Some((Binding::Use { path, external }, at)), _) => {
                (self.import_path(at, path, *external)?, 1)
            }
            (None, "Drop") if segs.len() == 1 => (vec!["std".to_owned(), "ops".to_owned()], 0),
            (None, "process" | "ops") => (vec!["std".to_owned()], 0),
            (None, _) => (Vec::new(), 0),
        };
        full.extend(segs[skip..].iter().cloned());
        Some(full)
    }

    /// The absolute module path and name an item path written here refers to, following a
    /// visible `use` import of its first segment (`use crate::other as catalog`). A crate
    /// import (`use ::catalog as c`) names no local item.
    fn resolve_item(&self, segs: &[&str]) -> Option<Vec<String>> {
        if let Some((Binding::Use { path, external }, at)) =
            segs.first().and_then(|s| self.binding(s))
        {
            if *external {
                return None;
            }
            let imported: Vec<&str> = path
                .iter()
                .map(String::as_str)
                .chain(segs[1..].iter().copied())
                .collect();
            return resolve_item_path(&self.scopes[at].module, &imported);
        }
        resolve_item_path(self.module(), segs)
    }

    fn emit(&mut self, lint_id: &'static str, span: Span, message: impl Into<String>) {
        if self.is_suppressed(lint_id) {
            return;
        }
        let start = span.start();
        self.findings.push(Finding {
            lint_id,
            file: self.path.clone(),
            // proc-macro2 (span-locations) reports 1-based line, 0-based column.
            line: start.line,
            col: start.column + 1,
            message: message.into(),
        });
    }

    fn is_suppressed(&self, lint_id: &str) -> bool {
        let tok = super::catalog::suppress_token(lint_id);
        self.suppressed
            .iter()
            .any(|frame| frame.contains(&tok) || frame.contains("all"))
    }

    /// Push the `#[allow(dreamvm::..)]` frame for an item; returns whether a
    /// frame was pushed so the caller pops exactly once.
    fn push_suppressions(&mut self, attrs: &[syn::Attribute]) {
        self.suppressed.push(parse_suppressions(attrs));
    }

    fn pop_suppressions(&mut self) {
        self.suppressed.pop();
    }
}

impl<'ast> Visit<'ast> for Scanner {
    // -- Items: suppression frames + scope flags ---------------------------

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        self.push_suppressions(&i.attrs);
        let is_drop = i
            .trait_
            .as_ref()
            .is_some_and(|(_, path, _)| self.is_destructor_trait(path));
        if is_drop {
            self.in_drop_impl += 1;
        }
        visit::visit_item_impl(self, i);
        if is_drop {
            self.in_drop_impl -= 1;
        }
        self.pop_suppressions();
    }

    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        self.push_suppressions(&i.attrs);
        let is_async = i.sig.asyncness.is_some();
        let is_bif = attrs_have_last(&i.attrs, "bif");
        if is_async {
            self.in_async_fn += 1;
        }
        if is_bif {
            self.in_bif_fn += 1;
        }
        visit::visit_item_fn(self, i);
        if is_async {
            self.in_async_fn -= 1;
        }
        if is_bif {
            self.in_bif_fn -= 1;
        }
        self.pop_suppressions();
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        self.push_suppressions(&i.attrs);
        let is_async = i.sig.asyncness.is_some();
        let is_bif = attrs_have_last(&i.attrs, "bif");
        if is_async {
            self.in_async_fn += 1;
        }
        if is_bif {
            self.in_bif_fn += 1;
        }
        visit::visit_impl_item_fn(self, i);
        if is_async {
            self.in_async_fn -= 1;
        }
        if is_bif {
            self.in_bif_fn -= 1;
        }
        self.pop_suppressions();
    }

    fn visit_item_struct(&mut self, i: &'ast syn::ItemStruct) {
        self.push_suppressions(&i.attrs);
        visit::visit_item_struct(self, i);
        self.pop_suppressions();
    }

    fn visit_item_enum(&mut self, i: &'ast syn::ItemEnum) {
        self.push_suppressions(&i.attrs);
        visit::visit_item_enum(self, i);
        self.pop_suppressions();
    }

    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        self.push_suppressions(&i.attrs);
        if let Some((_, items)) = &i.content {
            let mut module = self.module().to_vec();
            module.push(i.ident.to_string());
            self.scopes.push(Scope::new(module, true, items));
            visit::visit_item_mod(self, i);
            self.scopes.pop();
        }
        self.pop_suppressions();
    }

    fn visit_file(&mut self, f: &'ast syn::File) {
        self.scopes
            .push(Scope::new(self.file_module.clone(), true, &f.items));
        visit::visit_file(self, f);
        self.scopes.pop();
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        let items = b.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        self.scopes
            .push(Scope::new(self.module().to_vec(), false, items));
        visit::visit_block(self, b);
        self.scopes.pop();
    }

    // -- Loops -------------------------------------------------------------

    fn visit_expr_loop(&mut self, i: &'ast syn::ExprLoop) {
        self.in_loop += 1;
        visit::visit_expr_loop(self, i);
        self.in_loop -= 1;
    }

    fn visit_expr_for_loop(&mut self, i: &'ast syn::ExprForLoop) {
        self.in_loop += 1;
        visit::visit_expr_for_loop(self, i);
        self.in_loop -= 1;
    }

    fn visit_expr_while(&mut self, i: &'ast syn::ExprWhile) {
        self.in_loop += 1;
        visit::visit_expr_while(self, i);
        self.in_loop -= 1;
    }

    // -- Calls -------------------------------------------------------------

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        // Native process entries: the closure argument is process code. Fiber
        // bodies additionally carry the suspension-specific `in_fiber` scope.
        // Only closure arguments get the scope; the callee and any other
        // argument keep the incoming one. The match is on the constructor's
        // spelling (`fiber` / `thread`), not on a resolved `ProcessSpec`.
        if let syn::Expr::Path(p) = &*c.func {
            let last = p.path.segments.last();
            let has_closure = c.args.iter().any(|a| matches!(a, syn::Expr::Closure(_)));
            let is_fiber_spawn = last.is_some_and(|s| s.ident == "fiber") && has_closure;
            let is_thread_spawn = last.is_some_and(|s| s.ident == "thread") && has_closure;
            if is_fiber_spawn || is_thread_spawn {
                visit::visit_expr(self, &c.func);
                for arg in &c.args {
                    if matches!(arg, syn::Expr::Closure(_)) {
                        self.in_process += 1;
                        self.in_fiber += u32::from(is_fiber_spawn);
                        visit::visit_expr(self, arg);
                        self.in_fiber -= u32::from(is_fiber_spawn);
                        self.in_process -= 1;
                    } else {
                        visit::visit_expr(self, arg);
                    }
                }
                return;
            }

            self.check_call_path(&p.path);
        }
        self.check_persistent_term_args(c.args.iter());
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        let method = m.method.to_string();
        let span = m.method.span();
        self.check_persistent_term_args(m.args.iter());

        // L001: `block_on` in a fiber body.
        if self.in_fiber > 0 && method == "block_on" {
            self.emit("DVM-L001", span, "block_on");
        }
        // L020: a `*_blocking` twin in an async / in-scheduler body.
        if (self.in_async_fn > 0 || self.in_bif_fn > 0) && BLOCKING_TWINS.contains(&method.as_str())
        {
            self.emit("DVM-L020", span, method.clone());
        }
        // L041: a runtime-effect method from a Drop impl.
        if self.in_drop_impl > 0 && DROP_EFFECT_METHODS.contains(&method.as_str()) {
            self.emit("DVM-L041", span, method.clone());
        }
        // L010: unwrap/expect in a Drop impl.
        if self.in_drop_impl > 0
            && matches!(
                method.as_str(),
                "unwrap" | "expect" | "unwrap_err" | "expect_err"
            )
        {
            self.emit("DVM-L010", span, format!("{method}()"));
        }
        visit::visit_expr_method_call(self, m);
    }

    // -- Paths (thread-local access) ---------------------------------------

    fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
        // `NAME` or `self::NAME` only: any other qualified path names another item.
        // Shadowing by a local binding is not tracked (syntax-only scan).
        if self.in_fiber > 0
            && (p.path.segments.len() == 1
                || (p.path.segments.len() == 2 && p.path.segments[0].ident == "self"))
            && let Some(last) = p.path.segments.last()
            && self.names.thread_locals.contains(&last.ident.to_string())
        {
            let name = last.ident.to_string();
            self.emit(
                "DVM-L002",
                last.ident.span(),
                format!("thread-local `{name}`"),
            );
        }
        visit::visit_expr_path(self, p);
    }

    // -- Macros (panic family in Drop) -------------------------------------

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if self.in_drop_impl > 0
            && let Some(last) = m.path.segments.last()
            && PANIC_MACROS.contains(&last.ident.to_string().as_str())
        {
            self.emit("DVM-L010", m.path.span(), format!("{}!", last.ident));
        }
        visit::visit_macro(self, m);
    }
}

impl Scanner {
    /// L030: a string-literal argument of a call or method call inside a
    /// loop that names `persistent_term:put` (the eval target). A literal in
    /// any other position is not evaluated.
    fn check_persistent_term_args<'a>(&mut self, args: impl Iterator<Item = &'a syn::Expr>) {
        if self.in_loop == 0 {
            return;
        }
        for arg in args {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = arg
                && s.value().contains("persistent_term:put")
            {
                self.emit(
                    "DVM-L030",
                    s.span(),
                    "call argument names persistent_term:put",
                );
            }
        }
    }

    /// Path-call rules: blocking I/O in a fiber, process-exit, spawn, ambient
    /// clock, and eval-backed `#[import]` in a loop.
    fn check_call_path(&mut self, path: &syn::Path) {
        let span = path.span();
        let segs = path_segments(path);
        let refs: Vec<&str> = segs.iter().map(String::as_str).collect();

        // L001: known-blocking std/tokio paths inside a fiber body.
        if self.in_fiber > 0 && is_blocking_path(&refs) {
            self.emit("DVM-L001", span, refs.join("::"));
        }
        // L011: process-exit / abort inside native process code.
        if (self.in_process > 0 || self.in_bif_fn > 0) && self.is_process_exit_path(path) {
            self.emit("DVM-L011", span, refs.join("::"));
        }
        // L012: bare thread::spawn / runtime creation inside process code.
        if (self.in_process > 0 || self.in_bif_fn > 0) && is_spawn_path(&refs) {
            self.emit("DVM-L012", span, refs.join("::"));
        }
        // L021: ambient clock read in process code (fiber body or #[bif]).
        if (self.in_fiber > 0 || self.in_bif_fn > 0) && is_ambient_clock_path(&refs) {
            self.emit("DVM-L021", span, refs.join("::"));
        }
        // L032 (advisory): a call, in a loop, to an eval-backed `#[import]` declared in this
        // file. The path is resolved from the call site's module (`f`, `module::f`,
        // `crate::module::f`, `super::f`); `module::eval::f` is the isolated route of a
        // declared import, while `module::apply::f` and `module::fiber::f` run under the
        // caller's pid and resolve to no declaration.
        if self.in_loop > 0
            && path.leading_colon.is_none()
            && let Some(last) = refs.last()
            && self.names_an_eval_import(&refs)
        {
            self.emit("DVM-L032", span, format!("{last}()"));
        }
    }

    fn names_an_eval_import(&self, refs: &[&str]) -> bool {
        let target: Vec<&str> = match refs {
            [owners @ .., "eval", name] if !owners.is_empty() => {
                owners.iter().copied().chain([*name]).collect()
            }
            _ => refs.to_vec(),
        };
        self.resolve_item(&target)
            .is_some_and(|declaration| self.names.imports.contains(&declaration))
    }

    /// The standard destructor trait: `Drop`, `ops::Drop`, `std::ops::Drop` or
    /// `core::ops::Drop`, unless a trait, module or import visible here owns the spelling.
    fn is_destructor_trait(&self, path: &syn::Path) -> bool {
        self.library_path(path).is_some_and(|full| {
            matches!(
                full.iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                ["std" | "core", "ops", "Drop"]
            )
        })
    }

    /// `std::process::exit` / `abort` and `libc::exit` / `_exit`, spelled in full or through
    /// the imported `process` / `libc` name, unless a module or import visible here owns that
    /// prefix. Any other qualifier (`crate::process::exit`) names someone else's item.
    fn is_process_exit_path(&self, path: &syn::Path) -> bool {
        self.library_path(path).is_some_and(|full| {
            matches!(
                full.iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                ["std", "process", "exit" | "abort"] | ["libc", "exit" | "_exit"]
            )
        })
    }
}

/// `thread_local!` or `std::thread_local!`.
fn is_thread_local_macro(path: &syn::Path) -> bool {
    path.is_ident("thread_local")
        || matches!(
            path_segments(path)
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["std", "thread_local"]
        )
}

/// The absolute path (module, then item name) a call path names when written in
/// `current_module`, per Rust's path rules for `crate::`, `self::`, `super::` and
/// module-relative spellings. `None` when `super::` climbs past the crate root.
fn resolve_item_path(current_module: &[String], segs: &[&str]) -> Option<Vec<String>> {
    let (name, owners) = segs.split_last()?;
    let (mut module, mut rest) = match owners.first() {
        Some(&"crate") => (Vec::new(), &owners[1..]),
        Some(&"self") => (current_module.to_vec(), &owners[1..]),
        _ => (current_module.to_vec(), owners),
    };
    if owners.first() == Some(&"super") {
        while rest.first() == Some(&"super") {
            module.pop()?;
            rest = &rest[1..];
        }
    }
    module.extend(rest.iter().map(|s| (*s).to_owned()));
    module.push((*name).to_owned());
    Some(module)
}

// ---------------------------------------------------------------------------
// Symbol tables + path helpers
// ---------------------------------------------------------------------------

/// Distinctive runtime-effect methods whose appearance in a `Drop` impl is the
/// L041 smell. Deliberately excludes generic verbs (`send`, `call`, `cast`,
/// `eval`, `sleep`) that collide with std/third-party method names -- those
/// stay a Tier-B (typed) concern.
const DROP_EFFECT_METHODS: &[&str] = &[
    "call_blocking",
    "compile_and_load_blocking",
    "eval_blocking",
    "send_blocking",
    "monotonic_ns",
    "system_time_ns",
];

/// The blocking twins (L020). DREAM-distinctive, so name-matching is safe.
const BLOCKING_TWINS: &[&str] = &[
    "call_blocking",
    "compile_and_load_blocking",
    "eval_blocking",
    "memory_stats_blocking",
    "process_summary_blocking",
    "send_blocking",
    "cast_blocking",
    "load_beam_bytes_blocking",
    "summary_blocking",
    "multi_call_blocking",
];

/// The panic family (L010).
const PANIC_MACROS: &[&str] = &[
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
];

fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments.iter().map(|s| s.ident.to_string()).collect()
}

fn attrs_have_last(attrs: &[syn::Attribute], want: &str) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == want))
}

/// A consecutive-window match: does `segs` contain `pat` as a run?
fn has_run(segs: &[&str], pat: &[&str]) -> bool {
    if pat.is_empty() || segs.len() < pat.len() {
        return false;
    }
    segs.windows(pat.len()).any(|w| w == pat)
}

fn last_two<'a>(segs: &'a [&str]) -> Option<(&'a str, &'a str)> {
    match segs {
        [.., a, b] => Some((*a, *b)),
        _ => None,
    }
}

/// std/tokio blocking calls (anchored on a `std`/`reqwest` prefix so a user's
/// own `fs`/`net` module does not trip it).
fn is_blocking_path(segs: &[&str]) -> bool {
    has_run(segs, &["std", "fs"])
        || has_run(segs, &["std", "net"])
        || has_run(segs, &["std", "thread", "sleep"])
        || has_run(segs, &["reqwest", "blocking"])
        || last_two(segs) == Some(("Handle", "block_on"))
}

fn is_spawn_path(segs: &[&str]) -> bool {
    last_two(segs) == Some(("thread", "spawn"))
        || last_two(segs) == Some(("Runtime", "new"))
        || matches!(
            last_two(segs),
            Some(("Builder", "new_multi_thread")) | Some(("Builder", "new_current_thread"))
        )
}

fn is_ambient_clock_path(segs: &[&str]) -> bool {
    matches!(
        last_two(segs),
        Some(("Instant", "now")) | Some(("SystemTime", "now"))
    )
}

/// Collect the `dreamvm::lNNN` (and `dreamvm::all`) tokens from an item's
/// `#[allow(..)]` attributes. The scanner respects them; whether rustc is also
/// silent about the tool lint (register_tool on nightly, else a benign
/// unknown-lint warning) is the user's toolchain concern.
fn parse_suppressions(attrs: &[syn::Attribute]) -> HashSet<String> {
    let mut out = HashSet::new();
    for attr in attrs {
        if !attr.path().is_ident("allow") {
            continue;
        }
        let _ = attr.parse_nested_meta(|meta| {
            let segs: Vec<String> = meta
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            if segs.len() == 2 && segs[0] == "dreamvm" {
                out.insert(segs[1].to_ascii_lowercase());
            }
            // Consume any `= value` / `(..)` payload so parsing continues.
            Ok(())
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sorted, deduped lint IDs the scanner emits for `src` (raw -- advisory
    /// lints included, before the report-level filter).
    fn ids(src: &str) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = scan_file(Path::new("t.rs"), src)
            .expect("fixture parses")
            .into_iter()
            .map(|f| f.lint_id)
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn fires(src: &str, id: &str) -> bool {
        ids(src).contains(&id)
    }

    #[test]
    fn l001_blocking_call_in_fiber() {
        let pos = r#"
            fn go() {
                ProcessSpec::fiber(|env| { std::fs::read("x"); });
            }
        "#;
        assert!(fires(pos, "DVM-L001"), "std::fs::read in a fiber must fire");
        let pos_block_on = r#"
            fn go() {
                ProcessSpec::fiber(|env| { handle.block_on(fut); });
            }
        "#;
        assert!(
            fires(pos_block_on, "DVM-L001"),
            "block_on in a fiber must fire"
        );
        // Negative: the same call outside a fiber body.
        let neg = r#"fn go() { std::fs::read("x"); }"#;
        assert!(
            !fires(neg, "DVM-L001"),
            "blocking call outside a fiber must not fire"
        );
    }

    #[test]
    fn l002_thread_local_in_fiber() {
        let pos = r#"
            thread_local! { static COUNTER: std::cell::Cell<u32> = std::cell::Cell::new(0); }
            fn go() {
                ProcessSpec::fiber(|env| { COUNTER.with(|c| c.get()); });
            }
        "#;
        assert!(
            fires(pos, "DVM-L002"),
            "thread-local access in a fiber must fire"
        );
        let neg = r#"
            thread_local! { static COUNTER: std::cell::Cell<u32> = std::cell::Cell::new(0); }
            fn go() { COUNTER.with(|c| c.get()); }
        "#;
        assert!(
            !fires(neg, "DVM-L002"),
            "thread-local access outside a fiber must not fire"
        );
    }

    #[test]
    fn l010_panic_in_drop() {
        let pos_panic = r#"struct R; impl Drop for R { fn drop(&mut self) { panic!("boom"); } }"#;
        assert!(fires(pos_panic, "DVM-L010"), "panic! in Drop must fire");
        let pos_unwrap =
            r#"struct R{o:Option<u8>} impl Drop for R { fn drop(&mut self) { self.o.unwrap(); } }"#;
        assert!(fires(pos_unwrap, "DVM-L010"), "unwrap in Drop must fire");
        let neg = r#"fn f() { panic!("fine here"); let x: Option<u8> = None; x.unwrap(); }"#;
        assert!(
            !fires(neg, "DVM-L010"),
            "panic/unwrap outside Drop must not fire"
        );
    }

    #[test]
    fn l011_process_exit_in_native() {
        let pos = r#"fn f() { ProcessSpec::thread(|_| { std::process::exit(1); }); }"#;
        assert!(fires(pos, "DVM-L011"), "process::exit must fire");
        let host = r#"fn main() { std::process::exit(1); }"#;
        assert!(
            !fires(host, "DVM-L011"),
            "host exit is outside process code"
        );
    }

    #[test]
    fn l012_spawn_outside_the_model() {
        let pos = r#"fn f() { ProcessSpec::fiber(|_| { std::thread::spawn(|| {}); }); }"#;
        assert!(fires(pos, "DVM-L012"), "thread::spawn must fire");
        let host = r#"fn main() { std::thread::spawn(|| {}); }"#;
        assert!(
            !fires(host, "DVM-L012"),
            "host spawn is outside process code"
        );
        let method = r#"fn f() { ProcessSpec::fiber(|_| pool.spawn(|| {})); }"#;
        assert!(
            !fires(method, "DVM-L012"),
            "a .spawn() method must not fire"
        );
    }

    #[test]
    fn l020_blocking_twin_in_wrong_tier() {
        let pos_async = r#"async fn f(env: E) { env.call_blocking(x); }"#;
        assert!(
            fires(pos_async, "DVM-L020"),
            "call_blocking in async must fire"
        );
        let pos_bif = r#"#[bif] fn f(env: E) { env.eval_blocking(x); }"#;
        assert!(
            fires(pos_bif, "DVM-L020"),
            "eval_blocking in a #[bif] must fire"
        );
        let pos_compile = r#"async fn f(node: Node) { node.compile_and_load_blocking(src); }"#;
        assert!(
            fires(pos_compile, "DVM-L020"),
            "compile_and_load_blocking in async must fire"
        );
        let pos_introspection = r#"async fn f(node: Node) { node.memory_stats_blocking(); }"#;
        assert!(
            fires(pos_introspection, "DVM-L020"),
            "memory_stats_blocking in async must fire"
        );
        // Negative: the blocking twin on the thread tier (a plain sync fn) is fine.
        let neg = r#"fn f(env: E) { env.call_blocking(x); }"#;
        assert!(
            !fires(neg, "DVM-L020"),
            "call_blocking in a plain fn must not fire"
        );
    }

    #[test]
    fn l021_ambient_clock_in_process() {
        let pos = r#"#[bif] fn f() { let _ = std::time::Instant::now(); }"#;
        assert!(fires(pos, "DVM-L021"), "Instant::now in a #[bif] must fire");
        let pos_fiber = r#"fn g() { ProcessSpec::fiber(|env| { let _ = SystemTime::now(); }); }"#;
        assert!(
            fires(pos_fiber, "DVM-L021"),
            "SystemTime::now in a fiber must fire"
        );
        // Negative: a clock read in ordinary (non-process) helper code.
        let neg = r#"fn f() { let _ = std::time::Instant::now(); }"#;
        assert!(
            !fires(neg, "DVM-L021"),
            "clock read outside process code must not fire"
        );
    }

    #[test]
    fn l030_persistent_term_put_in_loop() {
        let pos = r#"fn f(env: E) { for _ in 0..3 { env.eval("persistent_term:put(k, v)"); } }"#;
        assert!(
            fires(pos, "DVM-L030"),
            "persistent_term:put in a loop must fire"
        );
        let neg = r#"fn f(env: E) { env.eval("persistent_term:put(k, v)"); }"#;
        assert!(
            !fires(neg, "DVM-L030"),
            "persistent_term:put outside a loop must not fire"
        );
    }

    #[test]
    fn l032_hot_eval_import_advisory() {
        let pos = r#"
            #[import]
            fn lookup(k: u32) -> u32 { 0 }
            fn hot() { for k in 0..3u32 { let _ = lookup(k); } }
        "#;
        assert!(
            fires(pos, "DVM-L032"),
            "eval #[import] call in a loop must fire (raw)"
        );
        // Negative: #[import(process)] runs as the caller, not an isolated call.
        let neg_inline = r#"
            #[import(process)]
            fn lookup(k: u32) -> u32 { 0 }
            fn hot() { for k in 0..3u32 { let _ = lookup(k); } }
        "#;
        assert!(
            !fires(neg_inline, "DVM-L032"),
            "#[import(process)] must not fire"
        );
        // Negative: the import called outside a loop.
        let neg_flat = r#"
            #[import]
            fn lookup(k: u32) -> u32 { 0 }
            fn once() { let _ = lookup(1); }
        "#;
        assert!(
            !fires(neg_flat, "DVM-L032"),
            "import call outside a loop must not fire"
        );
    }

    #[test]
    fn l041_env_from_drop() {
        let pos = r#"struct R{ctx:BifCtx} impl Drop for R { fn drop(&mut self) { self.ctx.monotonic_ns(); } }"#;
        assert!(fires(pos, "DVM-L041"), "clock read from Drop must fire");
        // Negative: a generic verb (`send`) is deliberately NOT flagged (Tier-B).
        let neg_generic =
            r#"struct R{ctx:BifCtx} impl Drop for R { fn drop(&mut self) { self.env.send(m); } }"#;
        assert!(
            !fires(neg_generic, "DVM-L041"),
            "generic send from Drop stays Tier-B"
        );
        // Negative: clock read outside a Drop impl.
        let neg = r#"fn f(ctx: BifCtx) { ctx.monotonic_ns(); }"#;
        assert!(
            !fires(neg, "DVM-L041"),
            "clock read outside Drop must not fire"
        );
    }

    #[test]
    fn item_level_allow_suppresses() {
        let control = r#"struct R; impl Drop for R { fn drop(&mut self) { panic!(); } }"#;
        assert!(fires(control, "DVM-L010"), "control fires without an allow");

        let suppressed = r#"
            struct R;
            #[allow(dreamvm::l010)]
            impl Drop for R { fn drop(&mut self) { panic!(); } }
        "#;
        assert!(
            !fires(suppressed, "DVM-L010"),
            "#[allow(dreamvm::l010)] must suppress"
        );

        let all = r#"
            struct R;
            #[allow(dreamvm::all)]
            impl Drop for R { fn drop(&mut self) { panic!(); } }
        "#;
        assert!(
            !fires(all, "DVM-L010"),
            "#[allow(dreamvm::all)] must suppress"
        );

        // A non-matching allow leaves the finding.
        let other = r#"
            struct R;
            #[allow(dead_code)]
            impl Drop for R { fn drop(&mut self) { panic!(); } }
        "#;
        assert!(
            fires(other, "DVM-L010"),
            "an unrelated allow must not suppress"
        );
    }

    #[test]
    fn findings_carry_a_source_location() {
        let src = "struct R;\nimpl Drop for R { fn drop(&mut self) { panic!(); } }\n";
        let f = scan_file(Path::new("t.rs"), src).unwrap();
        let hit = f.iter().find(|f| f.lint_id == "DVM-L010").unwrap();
        assert_eq!(hit.line, 2, "panic! is on line 2");
        assert!(hit.col >= 1);
    }

    #[test]
    fn a_parse_error_is_surfaced_not_swallowed() {
        let bad = "fn f( {"; // not valid Rust
        assert!(scan_file(Path::new("t.rs"), bad).is_err());
    }

    #[test]
    fn process_scope_covers_only_closure_arguments() {
        let neg = r#"fn go() { ProcessSpec::thread(|env| {}, std::process::exit(1)); }"#;
        assert!(!fires(neg, "DVM-L011"), "a sibling argument is host code");
        let pos = r#"fn go() { ProcessSpec::thread(|env| { std::process::exit(1) }); }"#;
        assert!(fires(pos, "DVM-L011"), "the closure body is process code");
    }

    #[test]
    fn l002_needs_an_unqualified_thread_local_name() {
        let src = |reference: &str| {
            format!(
                "thread_local! {{ static COUNTER: u32 = 0; }}
                 fn go() {{ ProcessSpec::fiber(|env| {{ let _ = {reference}; }}); }}"
            )
        };
        assert!(fires(&src("COUNTER"), "DVM-L002"));
        assert!(fires(&src("self::COUNTER"), "DVM-L002"));
        assert!(!fires(&src("other::COUNTER"), "DVM-L002"));
    }

    #[test]
    fn l030_needs_the_literal_as_a_call_argument() {
        let neg = r#"fn f() { for _ in 0..3 { let _doc = "persistent_term:put(k, v)"; } }"#;
        assert!(!fires(neg, "DVM-L030"), "a bare literal is not evaluated");
        let pos = r#"fn f(env: E) { loop { eval(env, "persistent_term:put(k, v)"); } }"#;
        assert!(fires(pos, "DVM-L030"), "a call argument is evaluated");
    }

    #[test]
    fn l032_sees_bodyless_beam_module_imports_and_qualified_calls() {
        let src = |call: &str| {
            format!(
                "#[beam_module(\"lists\")]
                 mod catalog {{ #[import] pub fn lookup(k: u32) -> u32; }}
                 fn hot() {{ for k in 0..3u32 {{ let _ = {call}; }} }}"
            )
        };
        assert!(fires(&src("catalog::lookup(k)"), "DVM-L032"));
        assert!(!fires(&src("other::lookup(k)"), "DVM-L032"));
        let process = "#[beam_module(\"lists\")]
             mod catalog { #[import(process)] pub fn lookup(k: u32) -> u32; }
             fn hot() { for k in 0..3u32 { let _ = catalog::lookup(k); } }";
        assert!(!fires(process, "DVM-L032"));
    }

    #[test]
    fn l032_follows_the_generated_route_modules() {
        let src = |call: &str| {
            format!(
                "#[beam_module(\"lists\")]
                 mod catalog {{ #[import] pub fn lookup(k: u32) -> u32; }}
                 fn hot() {{ for k in 0..3u32 {{ let _ = {call}; }} }}"
            )
        };
        assert!(fires(
            &src("catalog::eval::lookup(&node, k, t)"),
            "DVM-L032"
        ));
        // The same-pid routes are not isolated calls.
        assert!(!fires(
            &src("catalog::apply::lookup(&mut ctx, k)"),
            "DVM-L032"
        ));
        assert!(!fires(
            &src("catalog::fiber::lookup(&mut f, k)"),
            "DVM-L032"
        ));
    }

    #[test]
    fn l020_covers_the_messaging_blocking_twins() {
        for twin in ["cast_blocking", "send_blocking"] {
            let src = format!("async fn f(n: N) {{ n.{twin}(a, b); }}");
            assert!(fires(&src, "DVM-L020"), "{twin} in async must fire");
        }
    }

    #[test]
    fn l011_needs_the_standard_exit_not_just_a_matching_suffix() {
        let call = |path: &str, prelude: &str| {
            format!("{prelude} fn f() {{ ProcessSpec::thread(|_| {{ {path}(1); }}); }}")
        };
        for (path, prelude) in [
            ("std::process::exit", ""),
            ("::std::process::abort", ""),
            ("process::exit", "use std::process;"),
            ("libc::_exit", ""),
        ] {
            assert!(fires(&call(path, prelude), "DVM-L011"), "{path} must fire");
        }
        for (path, prelude) in [
            ("crate::process::exit", ""),
            ("myapp::process::exit", ""),
            ("super::process::abort", ""),
            ("vendor::libc::exit", ""),
            // A module declared in this file owns the bare prefix.
            ("process::exit", "mod process { pub fn exit(_: i32) {} }"),
            ("libc::exit", "mod libc { pub fn exit(_: i32) {} }"),
        ] {
            assert!(
                !fires(&call(path, prelude), "DVM-L011"),
                "{path} must not fire"
            );
        }
    }

    #[test]
    fn l002_recognizes_the_standard_macro_spellings() {
        let src = |declaration: &str| {
            format!(
                "{declaration}
                 fn go() {{ ProcessSpec::fiber(|env| {{ let _ = COUNTER; }}); }}"
            )
        };
        for decl in [
            "thread_local! { static COUNTER: u32 = 0; }",
            "std::thread_local! { static COUNTER: u32 = 0; }",
            "::std::thread_local! { static COUNTER: u32 = 0; }",
        ] {
            assert!(fires(&src(decl), "DVM-L002"), "{decl}");
        }
        assert!(!fires(
            &src("other::thread_local! { static COUNTER: u32 = 0; }"),
            "DVM-L002"
        ));
    }

    #[test]
    fn destructor_scope_requires_the_standard_drop_trait() {
        let drop_body = "fn drop(&mut self) { panic!(); self.ctx.monotonic_ns(); }";
        let src = |trait_path: &str, prelude: &str| {
            format!("{prelude} struct R {{ env: E }} impl {trait_path} for R {{ {drop_body} }}")
        };
        for trait_path in ["Drop", "ops::Drop", "std::ops::Drop", "core::ops::Drop"] {
            let found = ids(&src(trait_path, ""));
            assert!(
                found.contains(&"DVM-L010") && found.contains(&"DVM-L041"),
                "{trait_path}: {found:?}"
            );
        }
        for (trait_path, prelude) in [
            ("my_crate::Drop", ""),
            ("crate::traits::Drop", ""),
            ("Drop", "trait Drop { fn drop(&mut self); }"),
            (
                "ops::Drop",
                "mod ops { pub trait Drop { fn drop(&mut self); } }",
            ),
        ] {
            let found = ids(&src(trait_path, prelude));
            assert!(
                !found.contains(&"DVM-L010") && !found.contains(&"DVM-L041"),
                "{trait_path}: {found:?}"
            );
        }
    }

    #[test]
    fn l032_resolves_a_call_to_the_declaration_it_names() {
        let hot = |body: &str| format!("fn hot() {{ for k in 0..3u32 {{ let _ = {body}; }} }}");
        // The import lives in `catalog`; the root's bare `lookup` is another function.
        let decl = "mod catalog { #[import] pub fn lookup(k: u32) -> u32 { 0 } }";
        let other = "fn lookup(k: u32) -> u32 { 0 }";
        assert!(!fires(
            &format!("{decl} {other} {}", hot("lookup(k)")),
            "DVM-L032"
        ));
        assert!(fires(
            &format!("{decl} {}", hot("catalog::lookup(k)")),
            "DVM-L032"
        ));
        assert!(fires(
            &format!("{decl} {}", hot("crate::catalog::lookup(k)")),
            "DVM-L032"
        ));
        assert!(fires(
            &format!("{decl} {}", hot("self::catalog::lookup(k)")),
            "DVM-L032"
        ));
        // The same spelling under a different owner is not the import.
        assert!(!fires(
            &format!("{decl} {}", hot("vendor::catalog::lookup(k)")),
            "DVM-L032"
        ));
        // A bare call resolves only inside the declaring module; `super::` climbs out.
        let inside = "mod catalog { #[import] pub fn lookup(k: u32) -> u32 { 0 }
                      pub fn hot() { for k in 0..3u32 { let _ = lookup(k); } } }";
        assert!(fires(inside, "DVM-L032"));
        let sibling = "mod catalog { #[import] pub fn lookup(k: u32) -> u32 { 0 } }
                       mod users { pub fn hot() { for k in 0..3u32 { let _ = lookup(k); } } }";
        assert!(!fires(sibling, "DVM-L032"));
        let via_super = "mod catalog { #[import] pub fn lookup(k: u32) -> u32 { 0 } }
                         mod users { pub fn hot() {
                             for k in 0..3u32 { let _ = super::catalog::lookup(k); } } }";
        assert!(fires(via_super, "DVM-L032"));
        let past_root = "#[import] fn lookup(k: u32) -> u32 { 0 }
                         fn hot() { for k in 0..3u32 { let _ = super::lookup(k); } }";
        assert!(!fires(past_root, "DVM-L032"));
    }

    fn fires_in_module(module: &[&str], src: &str, id: &str) -> bool {
        let module = module.iter().map(|m| (*m).to_owned()).collect();
        scan_source(Path::new("t.rs"), src, module)
            .expect("fixture parses")
            .iter()
            .any(|f| f.lint_id == id)
    }

    #[test]
    fn a_local_declaration_shadows_only_where_it_is_visible() {
        let exit = |scope: &str| {
            format!("{scope} fn f() {{ ProcessSpec::thread(|_| {{ process::exit(1); }}); }}")
        };
        // A sibling module's `process` or a deeper block's does not own this prefix.
        assert!(fires(
            &exit("use std::process; mod other { pub mod process { pub fn exit(_: i32) {} } }"),
            "DVM-L011"
        ));
        assert!(fires(
            &exit(
                "mod other { pub mod process {} } mod user { use std::process; pub fn f() { process::exit(1); } } fn g() { ProcessSpec::thread(|_| { process::exit(1); }); }"
            ),
            "DVM-L011"
        ));
        assert!(fires(
            &exit("use std::process; fn unrelated() { mod process { pub fn exit(_: i32) {} } }"),
            "DVM-L011"
        ));
        // The module that declares it, or a block that declares it, does own the prefix.
        assert!(!fires(
            &exit("mod process { pub fn exit(_: i32) {} }"),
            "DVM-L011"
        ));
        assert!(!fires(
            "fn f() { mod process { pub fn exit(_: i32) {} } ProcessSpec::thread(|_| { process::exit(1); }); }",
            "DVM-L011"
        ));
        // An import that names something else owns it too, as does a crate named `process`.
        assert!(!fires(&exit("use crate::other as process;"), "DVM-L011"));
        assert!(!fires(&exit("use other::process;"), "DVM-L011"));
        assert!(!fires(
            "fn f() { ProcessSpec::thread(|_| { ::process::exit(1); }); }",
            "DVM-L011"
        ));
        assert!(fires(
            "use std as s; fn f() { ProcessSpec::thread(|_| { s::process::exit(1); }); }",
            "DVM-L011"
        ));

        let drop_impl = |scope: &str, trait_path: &str| {
            format!(
                "{scope} struct R; impl {trait_path} for R {{ fn drop(&mut self) {{ panic!(); }} }}"
            )
        };
        // A sibling's private `Drop` trait does not hide the standard destructor.
        assert!(fires(
            &drop_impl("mod other { trait Drop {} }", "Drop"),
            "DVM-L010"
        ));
        assert!(!fires(&drop_impl("trait Drop {}", "Drop"), "DVM-L010"));
        assert!(!fires(
            &drop_impl("use crate::mine::Drop;", "Drop"),
            "DVM-L010"
        ));
        assert!(fires(
            &drop_impl("use std::ops::Drop as Destructor;", "Destructor"),
            "DVM-L010"
        ));
        assert!(!fires(&drop_impl("", "::ops::Drop"), "DVM-L010"));
        assert!(fires(&drop_impl("", "::std::ops::Drop"), "DVM-L010"));
        // A child module sees its parent's names only through `use super::*`.
        let nested = |glob: &str| {
            format!(
                "trait Drop {{}} mod inner {{ {glob} struct R; impl Drop for R {{ fn drop(&mut self) {{ panic!(); }} }} }}"
            )
        };
        assert!(fires(&nested(""), "DVM-L010"));
        assert!(!fires(&nested("use super::*;"), "DVM-L010"));
    }

    #[test]
    fn a_child_module_imports_through_its_parents_binding() {
        let exit = "ProcessSpec::thread(|_| { process::exit(1); });";
        // `use super::process` is the parent's `use std::process`.
        assert!(fires(
            &format!("use std::process; mod inner {{ use super::process; fn f() {{ {exit} }} }}"),
            "DVM-L011"
        ));
        assert!(fires(
            &format!(
                "use std::process; mod a {{ mod b {{ use super::super::process; fn f() {{ {exit} }} }} }}"
            ),
            "DVM-L011"
        ));
        assert!(fires(
            "use std::process; mod inner { fn f() { ProcessSpec::thread(|_| { super::process::exit(1); }); } }",
            "DVM-L011"
        ));
        // Renamed through the parent, and re-exported through a middle module.
        assert!(fires(
            &format!(
                "use std::process as p; mod inner {{ use super::p as process; fn f() {{ {exit} }} }}"
            ),
            "DVM-L011"
        ));
        // A parent that declares or imports something else, or nothing, owns the name.
        assert!(!fires(
            &format!("mod process {{}} mod inner {{ use super::process; fn f() {{ {exit} }} }}"),
            "DVM-L011"
        ));
        assert!(!fires(
            &format!(
                "use crate::other::process; mod inner {{ use super::process; fn f() {{ {exit} }} }}"
            ),
            "DVM-L011"
        ));
        assert!(!fires(
            &format!("mod inner {{ use super::process; fn f() {{ {exit} }} }}"),
            "DVM-L011"
        ));
        // `Drop` imported from a parent that took it from std.
        let drop_impl = |parent: &str| {
            format!(
                "{parent} mod inner {{ use super::Drop; struct R; impl Drop for R {{ fn drop(&mut self) {{ panic!(); }} }} }}"
            )
        };
        assert!(fires(&drop_impl("use std::ops::Drop;"), "DVM-L010"));
        assert!(!fires(&drop_impl("trait Drop {}"), "DVM-L010"));
    }

    #[test]
    fn l032_does_not_attribute_a_crate_path_to_a_local_declaration() {
        let decl = "#[beam_module(\"lists\")]
             mod catalog { #[import] pub fn lookup(k: u32) -> u32; }";
        let hot = |body: &str| format!("fn hot() {{ for k in 0..3u32 {{ {body} }} }}");
        let call = |path: &str| hot(&format!("let _ = {path}(k);"));
        assert!(fires(
            &format!(
                "{decl} use catalog as imported; {}",
                call("imported::lookup")
            ),
            "DVM-L032"
        ));
        assert!(!fires(
            &format!(
                "{decl} use ::catalog as imported; {}",
                call("imported::lookup")
            ),
            "DVM-L032"
        ));
        assert!(!fires(
            &format!(
                "{decl} use ::{{catalog as imported}}; {}",
                call("imported::lookup")
            ),
            "DVM-L032"
        ));
        assert!(!fires(
            &format!("{decl} {}", call("::catalog::lookup")),
            "DVM-L032"
        ));
    }

    #[test]
    fn l032_resolves_calls_from_the_containing_module_and_visible_imports() {
        let decl = "#[beam_module(\"lists\")]
             mod catalog { #[import] pub fn lookup(k: u32) -> u32; }";
        let hot = |body: &str| format!("fn hot() {{ for k in 0..3u32 {{ {body} }} }}");
        let call = |path: &str| hot(&format!("let _ = {path}(k);"));

        // In `src/worker.rs` the declaration is `crate::worker::catalog::lookup`.
        let worker = ["worker"];
        for path in [
            "catalog::lookup",
            "crate::worker::catalog::lookup",
            "self::catalog::lookup",
        ] {
            assert!(
                fires_in_module(&worker, &format!("{decl} {}", call(path)), "DVM-L032"),
                "{path}"
            );
        }
        assert!(!fires_in_module(
            &worker,
            &format!("{decl} {}", call("crate::catalog::lookup")),
            "DVM-L032"
        ));
        // A file at the crate root keeps the old reading.
        assert!(fires_in_module(
            &[],
            &format!("{decl} {}", call("crate::catalog::lookup")),
            "DVM-L032"
        ));
        assert!(!fires_in_module(
            &[],
            &format!("{decl} {}", call("crate::worker::catalog::lookup")),
            "DVM-L032"
        ));

        // An import that rebinds the module name sends the call elsewhere.
        let rebound = format!(
            "{decl} {}",
            hot("use crate::other as catalog; let _ = catalog::lookup(k);")
        );
        assert!(!fires_in_module(&[], &rebound, "DVM-L032"));
        assert!(!fires_in_module(
            &worker,
            &format!(
                "{decl} use crate::other as catalog; {}",
                call("catalog::lookup")
            ),
            "DVM-L032"
        ));
        // Importing the declaration itself, under its own or another name, still names it.
        assert!(fires_in_module(
            &worker,
            &format!("{decl} use self::catalog::lookup as find; {}", call("find")),
            "DVM-L032"
        ));
        // A rebinding in another function does not reach this one.
        assert!(fires_in_module(
            &[],
            &format!(
                "{decl} fn elsewhere() {{ use crate::other as catalog; }} {}",
                call("catalog::lookup")
            ),
            "DVM-L032"
        ));
    }

    #[test]
    fn a_source_file_knows_its_module_within_its_crate() {
        let parts = |p: &str| {
            let parts: Vec<String> = p.split('/').map(str::to_owned).collect();
            source_module_path(&parts)
        };
        assert_eq!(parts("lib.rs"), Vec::<String>::new());
        assert_eq!(parts("main.rs"), Vec::<String>::new());
        assert_eq!(parts("worker.rs"), ["worker"]);
        assert_eq!(parts("worker/mod.rs"), ["worker"]);
        assert_eq!(parts("worker/pool.rs"), ["worker", "pool"]);
        assert_eq!(parts("bin/tool.rs"), Vec::<String>::new());
        assert_eq!(parts("bin/tool/main.rs"), Vec::<String>::new());
        assert_eq!(parts("bin/tool/util.rs"), ["util"]);

        // Only a crate's `src` tree has a module path; a stray `src` directory does not.
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir(&src).unwrap();
        assert!(file_module_path(&src.join("worker.rs")).is_empty());
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        assert_eq!(file_module_path(&src.join("worker.rs")), ["worker"]);
        assert!(file_module_path(&tmp.path().join("build.rs")).is_empty());
    }

    #[test]
    fn comment_suppression_works_on_stable_rust() {
        let suppressed = r#"
            fn go() {
                ProcessSpec::fiber(|env| { std::fs::read("x"); }); // dreamvm-allow(l001)
            }
        "#;
        assert!(
            !fires(suppressed, "DVM-L001"),
            "dreamvm-allow comment must suppress the finding"
        );
        let suppressed_all = r#"
            fn go() {
                ProcessSpec::fiber(|env| { std::fs::read("x"); }); // dreamvm-allow(all)
            }
        "#;
        assert!(
            !fires(suppressed_all, "DVM-L001"),
            "dreamvm-allow(all) must suppress findings"
        );
        let not_suppressed = r#"
            fn go() {
                ProcessSpec::fiber(|env| { std::fs::read("x"); }); // dreamvm-allow(l002)
            }
        "#;
        assert!(
            fires(not_suppressed, "DVM-L001"),
            "wrong token must not suppress"
        );
    }

    #[test]
    fn only_line_comments_suppress_findings() {
        for tail in [
            r#"let _ = "// dreamvm-allow(l010)";"#,
            r##"let _ = r#"// dreamvm-allow(l010)"#;"##,
            "/* outer /* nested */ // dreamvm-allow(l010) */",
        ] {
            let source =
                format!("impl Drop for Guard {{ fn drop(&mut self) {{ panic!(); {tail} }} }}");
            assert!(fires(&source, "DVM-L010"), "{tail}");
        }

        for marker in [
            "//dreamvm-allow(l010)",
            "//  dreamvm-allow(l010)",
            "//\t dreamvm-allow(l010)",
        ] {
            let source = format!(
                "impl Drop for Guard {{ fn drop(&mut self) {{ let _ = '/'; panic!(); {marker}\n}} }}"
            );
            assert!(!fires(&source, "DVM-L010"), "{marker}");
        }
    }
}
