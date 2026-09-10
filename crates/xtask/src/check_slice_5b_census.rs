//! Generate and verify the C1 Slice 5b selected legacy-authority census.
//!
//! This is deliberately a source checkpoint, not the selected compilation
//! matrix. It parses production Rust sources, evaluates item-level cfgs for the
//! exact migration composition, and records every remaining legacy holder or
//! authority spelling. The committed manifest makes movement and deletion
//! reviewable without turning a prose count into a second inventory.

use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

const CENSUS_PATH: &str = "docs/design/term/slice-5b-negative-census.toml";
const EXCEPTIONS_PATH: &str = "docs/design/term/slice-5b-census-exceptions.toml";
const SELECTED_FEATURE: &str = "term-heap-kernel-migration";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Category {
    DetachedTerm,
    LegacyHeap,
    LegacyNativeProduct,
    LegacyRootset,
    MailboxOwnershipFlag,
    OwningTerm,
}

impl Category {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DetachedTerm => "detached-term",
            Self::LegacyHeap => "legacy-heap",
            Self::LegacyNativeProduct => "legacy-native-product",
            Self::LegacyRootset => "legacy-rootset",
            Self::MailboxOwnershipFlag => "mailbox-ownership-flag",
            Self::OwningTerm => "owning-term",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [
            Self::DetachedTerm,
            Self::LegacyHeap,
            Self::LegacyNativeProduct,
            Self::LegacyRootset,
            Self::MailboxOwnershipFlag,
            Self::OwningTerm,
        ]
        .into_iter()
        .find(|category| category.as_str() == value)
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Locus {
    category: Category,
    path: String,
    owner: String,
    ast_path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Finding {
    locus: Locus,
    construct: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Exception {
    locus: Locus,
    construct: String,
    reason: String,
}

/// Verify, or deliberately regenerate, the exact selected legacy-authority
/// census.
pub(crate) fn cmd_check_slice_5b_census(write: bool) -> Result<(), String> {
    let root = workspace_root()?;
    let findings = collect_workspace_findings(&root)?;
    let exceptions = parse_exceptions(&root)?;
    let debt = apply_exceptions(&findings, &exceptions)?;
    let rendered = render_census(&debt, &exceptions);
    let census_path = root.join(CENSUS_PATH);

    if write {
        fs::write(&census_path, rendered)
            .map_err(|error| format!("write {CENSUS_PATH}: {error}"))?;
        eprintln!(
            "check-slice-5b-census: wrote {CENSUS_PATH} ({} debt loci, {} exceptions)",
            debt.len(),
            exceptions.len()
        );
        return Ok(());
    }

    let committed = fs::read_to_string(&census_path)
        .map_err(|error| format!("read {CENSUS_PATH}: {error}; run with --write"))?;
    if committed != rendered {
        return Err(format!(
            "{CENSUS_PATH} does not match selected production source; run \
             `cargo xtask check-slice-5b-census --write` and review every changed locus"
        ));
    }

    eprintln!(
        "check-slice-5b-census: ok ({} debt loci, {} structural exceptions)",
        debt.len(),
        exceptions.len()
    );
    Ok(())
}

fn collect_workspace_findings(root: &Path) -> Result<Vec<Finding>, String> {
    let units = production_rust_sources(root)?;
    let mut findings = Vec::new();
    let mut loci = BTreeSet::new();

    for unit in units {
        let mut visitor = CensusVisitor::new(
            unit.path.clone(),
            unit.crate_name,
            unit.module_prefix,
            &unit.file.items,
        );
        visitor.visit_file(&unit.file);
        for finding in visitor.findings {
            if !loci.insert(finding.locus.clone()) {
                return Err(format!(
                    "duplicate Slice 5b census identity {}:{}:{} [{}]",
                    finding.locus.path,
                    finding.locus.owner,
                    finding.locus.ast_path,
                    finding.locus.category.as_str()
                ));
            }
            findings.push(finding);
        }
    }
    findings.sort_by(|left, right| left.locus.cmp(&right.locus));
    Ok(findings)
}

struct SourceUnit {
    path: String,
    crate_name: String,
    module_prefix: Vec<String>,
    file: syn::File,
}

struct DiscoveryContext<'a> {
    root: &'a Path,
    crate_name: &'a str,
}

fn production_rust_sources(root: &Path) -> Result<Vec<SourceUnit>, String> {
    let crates_dir = root.join("crates");
    let mut crate_dirs = fs::read_dir(&crates_dir)
        .map_err(|error| format!("read {}: {error}", crates_dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_runtime_crate_name)
        })
        .collect::<Vec<_>>();
    crate_dirs.sort();

    let mut units = Vec::new();
    let mut seen = BTreeSet::new();
    for crate_dir in crate_dirs {
        let manifest_path = crate_dir.join("Cargo.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let manifest = fs::read_to_string(&manifest_path)
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?
            .parse::<toml::Value>()
            .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?;
        let roots = crate_target_roots(&crate_dir, &manifest)?;
        let crate_name = crate_dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("filtered UTF-8 crate directory")
            .replace('-', "_");
        let context = DiscoveryContext {
            root,
            crate_name: &crate_name,
        };
        for source in roots {
            let module_dir = source
                .parent()
                .expect("crate source root has a parent")
                .to_path_buf();
            discover_source_unit(
                &context,
                &source,
                &module_dir,
                vec![crate_name.clone()],
                &mut seen,
                &mut units,
            )?;
        }
    }
    units.sort_by(|left, right| {
        (&left.path, &left.module_prefix).cmp(&(&right.path, &right.module_prefix))
    });
    Ok(units)
}

fn is_runtime_crate_name(crate_name: &str) -> bool {
    crate_name.starts_with("dreamvm-")
        && crate_name != "dreamvm-acceptance"
        && crate_name != "dreamvm-test-fixtures"
        && crate_name != "dreamvm-test-harness"
        && crate_name != "dreamvm-test-macro"
        && crate_name != "dreamvm-test-toolchain"
        && crate_name != "dreamvm-bif-macro"
        && crate_name != "dreamvm-liveview-macro"
        && crate_name != "dreamvm-nif-derive"
        && crate_name != "dreamvm-rustler-macros"
}

fn crate_target_roots(crate_dir: &Path, manifest: &toml::Value) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::new();
    let lib_path = manifest
        .get("lib")
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("path"))
        .and_then(toml::Value::as_str)
        .map_or_else(|| crate_dir.join("src/lib.rs"), |path| crate_dir.join(path));
    if lib_path.is_file() {
        roots.push(lib_path);
    }
    let main = crate_dir.join("src/main.rs");
    if main.is_file() {
        roots.push(main);
    }
    if let Some(bins) = manifest.get("bin").and_then(toml::Value::as_array) {
        for (index, bin) in bins.iter().enumerate() {
            let Some(table) = bin.as_table() else {
                return Err(format!(
                    "{} [[bin]] row {} must be a table",
                    crate_dir.join("Cargo.toml").display(),
                    index + 1
                ));
            };
            if let Some(path) = table.get("path").and_then(toml::Value::as_str) {
                let path = crate_dir.join(path);
                if path.is_file() {
                    roots.push(path);
                }
            }
        }
    }
    let autobins = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("autobins"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);
    if autobins {
        let bin_dir = crate_dir.join("src/bin");
        if bin_dir.is_dir() {
            let mut bins = fs::read_dir(&bin_dir)
                .map_err(|error| format!("read {}: {error}", bin_dir.display()))?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension().is_some_and(|extension| extension == "rs")
                        || path.join("main.rs").is_file()
                })
                .map(|path| {
                    if path.is_dir() {
                        path.join("main.rs")
                    } else {
                        path
                    }
                })
                .collect::<Vec<_>>();
            roots.append(&mut bins);
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

fn discover_source_unit(
    context: &DiscoveryContext<'_>,
    source: &Path,
    module_dir: &Path,
    module_prefix: Vec<String>,
    seen: &mut BTreeSet<(PathBuf, Vec<String>)>,
    units: &mut Vec<SourceUnit>,
) -> Result<(), String> {
    let canonical_source = source
        .canonicalize()
        .map_err(|error| format!("resolve {}: {error}", source.display()))?;
    let canonical_root = context
        .root
        .canonicalize()
        .map_err(|error| format!("resolve {}: {error}", context.root.display()))?;
    let relative = canonical_source
        .strip_prefix(&canonical_root)
        .map_err(|_| {
            format!(
                "selected production source {} escapes the workspace",
                source.display()
            )
        })?;
    let path = relative
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 selected source path {}", relative.display()))?
        .replace('\\', "/");
    if !seen.insert((canonical_source.clone(), module_prefix.clone())) {
        return Ok(());
    }

    let text =
        fs::read_to_string(&canonical_source).map_err(|error| format!("read {path}: {error}"))?;
    let file = syn::parse_file(&text).map_err(|error| format!("parse {path}: {error}"))?;
    discover_child_modules(
        context,
        &canonical_source,
        module_dir,
        &module_prefix,
        &file.items,
        seen,
        units,
    )?;
    units.push(SourceUnit {
        path,
        crate_name: context.crate_name.to_owned(),
        module_prefix,
        file,
    });
    Ok(())
}

fn discover_child_modules(
    context: &DiscoveryContext<'_>,
    source: &Path,
    module_dir: &Path,
    module_prefix: &[String],
    items: &[syn::Item],
    seen: &mut BTreeSet<(PathBuf, Vec<String>)>,
    units: &mut Vec<SourceUnit>,
) -> Result<(), String> {
    for item in items {
        if !selected_attrs(item_attrs(item)) {
            continue;
        }
        match item {
            syn::Item::Mod(module) => {
                let mut child_prefix = module_prefix.to_vec();
                child_prefix.push(module.ident.to_string());
                if let Some((_, items)) = &module.content {
                    discover_child_modules(
                        context,
                        source,
                        &module_dir.join(module.ident.to_string()),
                        &child_prefix,
                        items,
                        seen,
                        units,
                    )?;
                    continue;
                }
                let explicit = module.attrs.iter().find_map(|attr| {
                    if !attr.path().is_ident("path") {
                        return None;
                    }
                    match &attr.meta {
                        syn::Meta::NameValue(value) => match &value.value {
                            syn::Expr::Lit(expr) => match &expr.lit {
                                syn::Lit::Str(path) => Some(path.value()),
                                _ => None,
                            },
                            _ => None,
                        },
                        _ => None,
                    }
                });
                let candidates = if let Some(explicit) = explicit {
                    vec![module_dir.join(explicit)]
                } else {
                    let name = module.ident.to_string();
                    vec![
                        module_dir.join(format!("{name}.rs")),
                        module_dir.join(name).join("mod.rs"),
                    ]
                };
                let Some(child) = candidates.into_iter().find(|path| path.is_file()) else {
                    return Err(format!(
                        "selected module {} in {} has no source file",
                        module.ident,
                        source.display()
                    ));
                };
                let child_module_dir = if child.file_name().is_some_and(|name| name == "mod.rs") {
                    child.parent().expect("mod.rs has parent").to_path_buf()
                } else {
                    module_dir.join(module.ident.to_string())
                };
                discover_source_unit(
                    context,
                    &child,
                    &child_module_dir,
                    child_prefix,
                    seen,
                    units,
                )?;
            }
            syn::Item::Macro(item_macro) if item_macro.mac.path.is_ident("include") => {
                let Ok(path) = syn::parse2::<syn::LitStr>(item_macro.mac.tokens.clone()) else {
                    continue;
                };
                let included = source
                    .parent()
                    .expect("source file has parent")
                    .join(path.value());
                if included.is_file() {
                    discover_source_unit(
                        context,
                        &included,
                        module_dir,
                        module_prefix.to_vec(),
                        seen,
                        units,
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
struct TermBindings {
    terms: BTreeSet<String>,
    modules: BTreeSet<String>,
}

impl TermBindings {
    fn extend(&mut self, other: Self) {
        self.terms.extend(other.terms);
        self.modules.extend(other.modules);
    }
}

fn term_bindings(items: &[syn::Item], crate_owns_term: bool) -> TermBindings {
    let mut bindings = TermBindings::default();
    if crate_owns_term {
        bindings.terms.insert("Term".to_owned());
    }
    for item in items {
        let syn::Item::Use(item_use) = item else {
            continue;
        };
        if selected_attrs(&item_use.attrs) {
            collect_term_use(&item_use.tree, &mut Vec::new(), &mut bindings);
        }
    }
    bindings
}

fn collect_term_use(tree: &syn::UseTree, prefix: &mut Vec<String>, bindings: &mut TermBindings) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect_term_use(&path.tree, prefix, bindings);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let mut full = prefix.clone();
            full.push(name.ident.to_string());
            if full == ["dreamvm_term", "Term"] {
                bindings.terms.insert("Term".to_owned());
            } else if full == ["dreamvm_term", "self"] {
                bindings.modules.insert("dreamvm_term".to_owned());
            }
        }
        syn::UseTree::Rename(rename) => {
            let mut full = prefix.clone();
            full.push(rename.ident.to_string());
            if full == ["dreamvm_term", "Term"] {
                bindings.terms.insert(rename.rename.to_string());
            } else if full == ["dreamvm_term", "self"] || full == ["dreamvm_term"] {
                bindings.modules.insert(rename.rename.to_string());
            }
        }
        syn::UseTree::Glob(_)
            if prefix.len() == 1 && prefix.first().is_some_and(|name| name == "dreamvm_term") =>
        {
            bindings.terms.insert("Term".to_owned());
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_term_use(item, prefix, bindings);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

fn is_super_glob_use(item: &syn::Item) -> bool {
    matches!(
        item,
        syn::Item::Use(item_use)
            if selected_attrs(&item_use.attrs)
                && matches!(
                    &item_use.tree,
                    syn::UseTree::Path(path)
                        if path.ident == "super"
                            && matches!(&*path.tree, syn::UseTree::Glob(_))
                )
    )
}

struct CensusVisitor {
    path: String,
    crate_name: String,
    owners: Vec<String>,
    members: Vec<String>,
    term_bindings: Vec<TermBindings>,
    owner_occurrence: BTreeMap<(String, String), usize>,
    occurrence_by_context: BTreeMap<(String, Category), usize>,
    findings: Vec<Finding>,
}

impl CensusVisitor {
    fn new(
        path: String,
        crate_name: String,
        module_prefix: Vec<String>,
        items: &[syn::Item],
    ) -> Self {
        let root_bindings = term_bindings(items, crate_name == "dreamvm_term");
        Self {
            path,
            crate_name,
            owners: module_prefix,
            members: Vec::new(),
            term_bindings: vec![root_bindings],
            owner_occurrence: BTreeMap::new(),
            occurrence_by_context: BTreeMap::new(),
            findings: Vec::new(),
        }
    }

    fn record(&mut self, category: Category, construct: String) {
        let owner = if self.owners.is_empty() {
            "file".to_owned()
        } else {
            self.owners.join("::")
        };
        let member = if self.members.is_empty() {
            "body".to_owned()
        } else {
            self.members.join("/")
        };
        let ordinal = self
            .occurrence_by_context
            .entry((format!("{owner}/{member}"), category))
            .or_default();
        let ast_path = format!("{member}/{}[{ordinal}]", category.as_str());
        *ordinal += 1;
        self.findings.push(Finding {
            locus: Locus {
                category,
                path: self.path.clone(),
                owner,
                ast_path,
            },
            construct,
        });
    }

    fn with_owner(&mut self, owner: String, f: impl FnOnce(&mut Self)) {
        let parent = self.owners.join("::");
        let ordinal = self
            .owner_occurrence
            .entry((parent, owner.clone()))
            .or_default();
        let qualified = format!("{owner}[{ordinal}]");
        *ordinal += 1;
        self.owners.push(qualified);
        f(self);
        self.owners.pop();
    }

    fn with_member(&mut self, member: String, f: impl FnOnce(&mut Self)) {
        self.members.push(member);
        f(self);
        self.members.pop();
    }

    fn with_term_bindings(&mut self, bindings: TermBindings, f: impl FnOnce(&mut Self)) {
        self.term_bindings.push(bindings);
        f(self);
        self.term_bindings.pop();
    }

    fn is_legacy_term_path(&self, path: &syn::Path) -> bool {
        let segments = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        match segments.as_slice() {
            [name] => self
                .term_bindings
                .iter()
                .rev()
                .any(|bindings| bindings.terms.contains(name)),
            [module, name] if name == "Term" => self
                .term_bindings
                .iter()
                .rev()
                .any(|bindings| bindings.modules.contains(module)),
            segments
                if segments
                    .first()
                    .is_some_and(|segment| segment == "dreamvm_term")
                    && segments.last().is_some_and(|segment| segment == "Term") =>
            {
                true
            }
            segments
                if self.crate_name == "dreamvm_term"
                    && segments.last().is_some_and(|segment| segment == "Term") =>
            {
                true
            }
            _ => false,
        }
    }
}

impl<'ast> Visit<'ast> for CensusVisitor {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let items = block
            .stmts
            .iter()
            .filter_map(|statement| match statement {
                syn::Stmt::Item(item) => Some(item.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let bindings = term_bindings(&items, false);
        self.with_term_bindings(bindings, |visitor| visit::visit_block(visitor, block));
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = item_attrs(item);
        if !selected_attrs(attrs) {
            return;
        }
        let owner = item_owner(item);
        self.with_owner(owner, |visitor| visit::visit_item(visitor, item));
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let Some((_, items)) = &module.content else {
            visit::visit_item_mod(self, module);
            return;
        };
        let mut bindings = term_bindings(items, false);
        if items.iter().any(is_super_glob_use) {
            bindings.extend(self.term_bindings.last().cloned().unwrap_or_default());
        }
        self.with_term_bindings(bindings, |visitor| {
            visit::visit_item_mod(visitor, module);
        });
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !selected_attrs(impl_item_attrs(item)) {
            return;
        }
        let owner = impl_item_owner(item);
        self.with_owner(owner, |visitor| visit::visit_impl_item(visitor, item));
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !selected_attrs(trait_item_attrs(item)) {
            return;
        }
        let owner = trait_item_owner(item);
        self.with_owner(owner, |visitor| visit::visit_trait_item(visitor, item));
    }

    fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
        if !selected_attrs(foreign_item_attrs(item)) {
            return;
        }
        visit::visit_foreign_item(self, item);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if !selected_attrs(&field.attrs) {
            return;
        }
        if field
            .ident
            .as_ref()
            .is_some_and(|ident| ident == "off_heap")
            && matches!(&field.ty, syn::Type::Path(path) if path.path.is_ident("bool"))
        {
            self.record(Category::MailboxOwnershipFlag, normalize_tokens(field));
        }
        let member = field
            .ident
            .as_ref()
            .map_or_else(|| "field:_".to_owned(), |ident| format!("field:{ident}"));
        self.with_member(member, |visitor| visit::visit_field(visitor, field));
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        if selected_attrs(&variant.attrs) {
            self.with_member(format!("variant:{}", variant.ident), |visitor| {
                visit::visit_variant(visitor, variant);
            });
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if selected_attrs(&arm.attrs) {
            visit::visit_arm(self, arm);
        }
    }

    fn visit_type_path(&mut self, type_path: &'ast syn::TypePath) {
        if let Some(segment) = type_path.path.segments.last() {
            let category = match segment.ident.to_string().as_str() {
                _ if self.is_legacy_term_path(&type_path.path) => Some(Category::OwningTerm),
                "OffHeapTerm" => Some(Category::DetachedTerm),
                "HeapRegions" => Some(Category::LegacyHeap),
                "LegacyRootsetAdapter" | "CollectorRootsetAdapter" => Some(Category::LegacyRootset),
                _ => None,
            };
            if let Some(category) = category {
                self.record(category, normalize_tokens(type_path));
            }
        }
        visit::visit_type_path(self, type_path);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "LegacyOwningAbi12")
        {
            self.record(Category::LegacyNativeProduct, normalize_tokens(path));
        }
        visit::visit_path(self, path);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        match item.ident.to_string().as_str() {
            "Term" if self.crate_name == "dreamvm_term" => {
                self.record(Category::OwningTerm, format!("struct {}", item.ident));
            }
            "OffHeapTerm" => {
                self.record(Category::DetachedTerm, format!("struct {}", item.ident));
            }
            "HeapRegions" => self.record(Category::LegacyHeap, format!("struct {}", item.ident)),
            "LegacyRootsetAdapter" | "CollectorRootsetAdapter" => {
                self.record(Category::LegacyRootset, format!("struct {}", item.ident));
            }
            _ => {}
        }
        visit::visit_item_struct(self, item);
    }
}

fn item_owner(item: &syn::Item) -> String {
    match item {
        syn::Item::Const(item) => format!("const {}", item.ident),
        syn::Item::Enum(item) => format!("enum {}", item.ident),
        syn::Item::Fn(item) => format!("fn {}", item.sig.ident),
        syn::Item::Impl(item) => format!("impl {}", normalize_tokens(&item.self_ty)),
        syn::Item::Mod(item) => format!("mod {}", item.ident),
        syn::Item::Static(item) => format!("static {}", item.ident),
        syn::Item::Struct(item) => format!("struct {}", item.ident),
        syn::Item::Trait(item) => format!("trait {}", item.ident),
        syn::Item::Type(item) => format!("type {}", item.ident),
        syn::Item::Union(item) => format!("union {}", item.ident),
        other => format!("item {}", normalize_tokens(other)),
    }
}

fn impl_item_owner(item: &syn::ImplItem) -> String {
    match item {
        syn::ImplItem::Const(item) => format!("const {}", item.ident),
        syn::ImplItem::Fn(item) => format!("fn {}", item.sig.ident),
        syn::ImplItem::Type(item) => format!("type {}", item.ident),
        syn::ImplItem::Macro(item) => format!("macro {}", normalize_tokens(&item.mac.path)),
        other => format!("impl-item {}", normalize_tokens(other)),
    }
}

fn trait_item_owner(item: &syn::TraitItem) -> String {
    match item {
        syn::TraitItem::Const(item) => format!("const {}", item.ident),
        syn::TraitItem::Fn(item) => format!("fn {}", item.sig.ident),
        syn::TraitItem::Type(item) => format!("type {}", item.ident),
        syn::TraitItem::Macro(item) => format!("macro {}", normalize_tokens(&item.mac.path)),
        other => format!("trait-item {}", normalize_tokens(other)),
    }
}

fn normalize_tokens(value: &impl ToTokens) -> String {
    value.to_token_stream().to_string()
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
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
        syn::Item::Verbatim(_) | _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        syn::ImplItem::Verbatim(_) | _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        syn::TraitItem::Verbatim(_) | _ => &[],
    }
}

fn foreign_item_attrs(item: &syn::ForeignItem) -> &[syn::Attribute] {
    match item {
        syn::ForeignItem::Fn(item) => &item.attrs,
        syn::ForeignItem::Static(item) => &item.attrs,
        syn::ForeignItem::Type(item) => &item.attrs,
        syn::ForeignItem::Macro(item) => &item.attrs,
        syn::ForeignItem::Verbatim(_) | _ => &[],
    }
}

fn selected_attrs(attrs: &[syn::Attribute]) -> bool {
    for attr in attrs {
        if attr.path().is_ident("cfg") {
            let syn::Meta::List(list) = &attr.meta else {
                return false;
            };
            let Ok(predicate) = syn::parse2::<syn::Meta>(list.tokens.clone()) else {
                return false;
            };
            if !cfg_may_be_selected(&predicate) {
                return false;
            }
        } else if attr.path().is_ident("cfg_attr") {
            let syn::Meta::List(list) = &attr.meta else {
                continue;
            };
            let Ok(arguments) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                continue;
            };
            let mut arguments = arguments.into_iter();
            let Some(condition) = arguments.next() else {
                continue;
            };
            if cfg_is_selected(&condition)
                && arguments.any(|nested| {
                    nested.path().is_ident("cfg")
                        && matches!(nested, syn::Meta::List(ref list) if syn::parse2::<syn::Meta>(list.tokens.clone()).is_ok_and(|predicate| !cfg_may_be_selected(&predicate)))
                })
            {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CfgTruth {
    False,
    Unknown,
    True,
}

fn cfg_may_be_selected(meta: &syn::Meta) -> bool {
    cfg_truth(meta) != CfgTruth::False
}

fn cfg_is_selected(meta: &syn::Meta) -> bool {
    cfg_truth(meta) == CfgTruth::True
}

fn cfg_truth(meta: &syn::Meta) -> CfgTruth {
    match meta {
        syn::Meta::Path(path) => match path.get_ident().map(ToString::to_string).as_deref() {
            Some("unix") if cfg!(unix) => CfgTruth::True,
            Some("unix") => CfgTruth::False,
            Some("windows") if cfg!(windows) => CfgTruth::True,
            Some("windows") => CfgTruth::False,
            Some("test" | "loom" | "acceptance" | "acceptance_strict_perf" | "docsrs") => {
                CfgTruth::False
            }
            Some("debug_assertions") | Some(_) => CfgTruth::Unknown,
            None => CfgTruth::False,
        },
        syn::Meta::NameValue(name_value) if name_value.path.is_ident("feature") => {
            if matches!(&name_value.value, syn::Expr::Lit(expr) if matches!(&expr.lit, syn::Lit::Str(value) if value.value() == SELECTED_FEATURE))
            {
                CfgTruth::True
            } else {
                CfgTruth::False
            }
        }
        syn::Meta::NameValue(name_value) => selected_target_value(name_value),
        syn::Meta::List(list) if list.path.is_ident("all") => {
            let Some(items) = parse_cfg_list(list) else {
                return CfgTruth::False;
            };
            if items.iter().any(|item| cfg_truth(item) == CfgTruth::False) {
                CfgTruth::False
            } else if items.iter().all(|item| cfg_truth(item) == CfgTruth::True) {
                CfgTruth::True
            } else {
                CfgTruth::Unknown
            }
        }
        syn::Meta::List(list) if list.path.is_ident("any") => {
            let Some(items) = parse_cfg_list(list) else {
                return CfgTruth::False;
            };
            if items.iter().any(|item| cfg_truth(item) == CfgTruth::True) {
                CfgTruth::True
            } else if items.iter().all(|item| cfg_truth(item) == CfgTruth::False) {
                CfgTruth::False
            } else {
                CfgTruth::Unknown
            }
        }
        syn::Meta::List(list) if list.path.is_ident("not") => {
            let Some(items) = parse_cfg_list(list) else {
                return CfgTruth::False;
            };
            if items.len() != 1 {
                CfgTruth::False
            } else {
                match cfg_truth(&items[0]) {
                    CfgTruth::False => CfgTruth::True,
                    CfgTruth::Unknown => CfgTruth::Unknown,
                    CfgTruth::True => CfgTruth::False,
                }
            }
        }
        _ => CfgTruth::False,
    }
}

fn parse_cfg_list(list: &syn::MetaList) -> Option<Vec<syn::Meta>> {
    list.parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        .ok()
        .map(|items| items.into_iter().collect())
}

fn selected_target_value(name_value: &syn::MetaNameValue) -> CfgTruth {
    let syn::Expr::Lit(expr) = &name_value.value else {
        return CfgTruth::False;
    };
    let syn::Lit::Str(value) = &expr.lit else {
        return CfgTruth::False;
    };
    let value = value.value();
    let matches = if name_value.path.is_ident("target_os") {
        value == std::env::consts::OS
    } else if name_value.path.is_ident("target_arch") {
        value == std::env::consts::ARCH
    } else if name_value.path.is_ident("target_family") {
        (value == "unix" && cfg!(unix)) || (value == "windows" && cfg!(windows))
    } else if name_value.path.is_ident("target_pointer_width") {
        value == usize::BITS.to_string()
    } else {
        return CfgTruth::Unknown;
    };
    if matches {
        CfgTruth::True
    } else {
        CfgTruth::False
    }
}

fn parse_exceptions(root: &Path) -> Result<Vec<Exception>, String> {
    let source = fs::read_to_string(root.join(EXCEPTIONS_PATH))
        .map_err(|error| format!("read {EXCEPTIONS_PATH}: {error}"))?;
    parse_exceptions_source(&source)
}

fn parse_exceptions_source(source: &str) -> Result<Vec<Exception>, String> {
    let document = source
        .parse::<toml::Value>()
        .map_err(|error| format!("parse {EXCEPTIONS_PATH}: {error}"))?;
    let table = document
        .as_table()
        .ok_or_else(|| format!("{EXCEPTIONS_PATH} root must be a table"))?;
    let allowed = BTreeSet::from(["schema_version", "exception"]);
    for key in table.keys() {
        if !allowed.contains(key.as_str()) {
            return Err(format!(
                "{EXCEPTIONS_PATH} has unknown top-level field {key:?}"
            ));
        }
    }
    if table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        != Some(1)
    {
        return Err(format!(
            "{EXCEPTIONS_PATH} schema_version must be integer 1"
        ));
    }
    let rows = table
        .get("exception")
        .map(|value| {
            value
                .as_array()
                .ok_or_else(|| format!("{EXCEPTIONS_PATH} exception must be an array of tables"))
        })
        .transpose()?
        .cloned()
        .unwrap_or_default();
    let mut parsed = Vec::new();
    let mut loci = BTreeSet::new();
    for (index, row) in rows.into_iter().enumerate() {
        let ordinal = index + 1;
        let row = row
            .as_table()
            .ok_or_else(|| format!("{EXCEPTIONS_PATH} exception {ordinal} must be a table"))?;
        let allowed = BTreeSet::from([
            "category",
            "path",
            "owner",
            "ast_path",
            "construct",
            "reason",
        ]);
        for key in row.keys() {
            if !allowed.contains(key.as_str()) {
                return Err(format!(
                    "{EXCEPTIONS_PATH} exception {ordinal} has unknown field {key:?}"
                ));
            }
        }
        let string = |field: &str| -> Result<String, String> {
            row.get(field)
                .and_then(toml::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    format!("{EXCEPTIONS_PATH} exception {ordinal} needs nonempty {field}")
                })
        };
        let category_name = string("category")?;
        let category = Category::parse(&category_name).ok_or_else(|| {
            format!("{EXCEPTIONS_PATH} exception {ordinal} has unknown category {category_name:?}")
        })?;
        let exception = Exception {
            locus: Locus {
                category,
                path: string("path")?,
                owner: string("owner")?,
                ast_path: string("ast_path")?,
            },
            construct: string("construct")?,
            reason: string("reason")?,
        };
        if !exception.locus.path.starts_with("crates/")
            || exception.locus.path.contains("..")
            || !exception.locus.path.ends_with(".rs")
        {
            return Err(format!(
                "{EXCEPTIONS_PATH} exception {ordinal} path must be canonical production Rust source"
            ));
        }
        if !loci.insert(exception.locus.clone()) {
            return Err(format!(
                "{EXCEPTIONS_PATH} repeats {}:{}:{} [{}]",
                exception.locus.path,
                exception.locus.owner,
                exception.locus.ast_path,
                exception.locus.category.as_str()
            ));
        }
        parsed.push(exception);
    }
    parsed.sort_by(|left, right| left.locus.cmp(&right.locus));
    Ok(parsed)
}

fn apply_exceptions(
    findings: &[Finding],
    exceptions: &[Exception],
) -> Result<Vec<Finding>, String> {
    let by_locus = findings
        .iter()
        .map(|finding| (finding.locus.clone(), finding))
        .collect::<BTreeMap<_, _>>();
    for exception in exceptions {
        let Some(finding) = by_locus.get(&exception.locus) else {
            return Err(format!(
                "stale Slice 5b exception {}:{}:{} [{}] matches no selected finding",
                exception.locus.path,
                exception.locus.owner,
                exception.locus.ast_path,
                exception.locus.category.as_str()
            ));
        };
        if finding.construct != exception.construct {
            return Err(format!(
                "stale Slice 5b exception {}:{}:{} [{}] expected construct {:?}, found {:?}",
                exception.locus.path,
                exception.locus.owner,
                exception.locus.ast_path,
                exception.locus.category.as_str(),
                exception.construct,
                finding.construct
            ));
        }
    }
    let exception_loci = exceptions
        .iter()
        .map(|exception| &exception.locus)
        .collect::<BTreeSet<_>>();
    Ok(findings
        .iter()
        .filter(|finding| !exception_loci.contains(&finding.locus))
        .cloned()
        .collect())
}

fn render_census(findings: &[Finding], exceptions: &[Exception]) -> String {
    let mut output = String::from(
        "# Generated by `cargo xtask check-slice-5b-census --write`.\n\
         # Do not edit. This is selected source debt, not proof of cutover readiness.\n\
         schema_version = 1\n\
         feature = \"term-heap-kernel-migration\"\n\n",
    );
    let counts = findings
        .iter()
        .fold(BTreeMap::new(), |mut counts, finding| {
            *counts.entry(finding.locus.category).or_insert(0usize) += 1;
            counts
        });
    for category in [
        Category::DetachedTerm,
        Category::LegacyHeap,
        Category::LegacyNativeProduct,
        Category::LegacyRootset,
        Category::MailboxOwnershipFlag,
        Category::OwningTerm,
    ] {
        output.push_str("[[category]]\n");
        push_toml_string(&mut output, "name", category.as_str());
        output.push_str(&format!(
            "current_debt_loci = {}\n\n",
            counts.get(&category).copied().unwrap_or(0)
        ));
    }
    for finding in findings {
        output.push_str("[[debt]]\n");
        push_toml_string(&mut output, "category", finding.locus.category.as_str());
        push_toml_string(&mut output, "path", &finding.locus.path);
        push_toml_string(&mut output, "owner", &finding.locus.owner);
        push_toml_string(&mut output, "ast_path", &finding.locus.ast_path);
        push_toml_string(&mut output, "construct", &finding.construct);
        output.push('\n');
    }
    for exception in exceptions {
        output.push_str("[[structural_exception]]\n");
        push_toml_string(&mut output, "category", exception.locus.category.as_str());
        push_toml_string(&mut output, "path", &exception.locus.path);
        push_toml_string(&mut output, "owner", &exception.locus.owner);
        push_toml_string(&mut output, "ast_path", &exception.locus.ast_path);
        push_toml_string(&mut output, "construct", &exception.construct);
        push_toml_string(&mut output, "reason", &exception.reason);
        output.push('\n');
    }
    if output.ends_with("\n\n") {
        output.pop();
    }
    output
}

fn push_toml_string(output: &mut String, key: &str, value: &str) {
    output.push_str(key);
    output.push_str(" = ");
    output.push_str(&toml::Value::String(value.to_owned()).to_string());
    output.push('\n');
}

fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|path| path.join("Cargo.toml").is_file() && path.join("crates").is_dir())
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(source: &str) -> Vec<Finding> {
        let source = format!("use dreamvm_term::Term;\n{source}");
        let file = syn::parse_file(&source).expect("fixture parses");
        let mut visitor = CensusVisitor::new(
            "crates/dreamvm-fixture/src/lib.rs".to_owned(),
            "dreamvm_fixture".to_owned(),
            vec!["dreamvm_fixture".to_owned()],
            &file.items,
        );
        visitor.visit_file(&file);
        visitor
            .findings
            .sort_by(|left, right| left.locus.cmp(&right.locus));
        visitor.findings
    }

    #[test]
    fn selected_cfg_keeps_selected_and_common_but_excludes_default_and_tests() {
        let found = findings(
            r#"
            struct Common { value: Term }
            #[cfg(feature = "term-heap-kernel-migration")]
            struct Selected { value: OffHeapTerm }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            struct DefaultOnly { value: Term }
            #[cfg(test)]
            struct TestOnly { value: Term }
            #[cfg(all(feature = "term-heap-kernel-migration", not(test)))]
            struct SelectedProduction { value: Term }
            "#,
        );
        assert_eq!(
            found
                .iter()
                .map(|finding| finding.locus.owner.clone())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "dreamvm_fixture::struct Common[0]".to_owned(),
                "dreamvm_fixture::struct Selected[0]".to_owned(),
                "dreamvm_fixture::struct SelectedProduction[0]".to_owned(),
            ])
        );
    }

    #[test]
    fn exact_ast_occurrences_keep_repeated_equal_constructs_distinct() {
        let found = findings("struct Holder { first: Term, second: Term }\n");
        assert_eq!(found.len(), 2);
        assert_ne!(found[0].locus, found[1].locus);
        assert_ne!(found[0].locus.ast_path, found[1].locus.ast_path);
    }

    #[test]
    fn structural_exception_must_match_exact_locus_and_construct() {
        let found = findings("struct Holder { value: Term }\n");
        let exact = Exception {
            locus: found[0].locus.clone(),
            construct: found[0].construct.clone(),
            reason: "fixture boundary".to_owned(),
        };
        assert!(
            apply_exceptions(&found, std::slice::from_ref(&exact))
                .expect("exact exception")
                .is_empty()
        );

        let mut stale = exact;
        stale.locus.ast_path.push_str("/moved");
        assert!(
            apply_exceptions(&found, &[stale])
                .expect_err("stale exception must fail")
                .contains("matches no selected finding")
        );
    }

    #[test]
    fn production_inventory_excludes_tooling_fixture_and_macro_crates() {
        assert!(is_runtime_crate_name("dreamvm-sched"));
        for excluded in [
            "xtask",
            "dreamvm-test-harness",
            "dreamvm-bif-macro",
            "dreamvm-nif-derive",
        ] {
            assert!(!is_runtime_crate_name(excluded), "{excluded}");
        }
    }

    #[test]
    fn module_walk_follows_only_selected_reachable_source_files() {
        let root = tempfile::tempdir().expect("workspace fixture");
        let src = root.path().join("crates/dreamvm-fixture/src");
        fs::create_dir_all(&src).expect("fixture source directory");
        fs::write(
            src.join("lib.rs"),
            r#"
                mod common;
                #[cfg(feature = "term-heap-kernel-migration")]
                mod selected;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                mod default_only;
            "#,
        )
        .expect("fixture root");
        fs::write(src.join("common.rs"), "struct Common { value: Term }\n").expect("common module");
        fs::write(src.join("selected.rs"), "struct Selected { value: Term }\n")
            .expect("selected module");
        fs::write(
            src.join("default_only.rs"),
            "struct DefaultOnly { value: Term }\n",
        )
        .expect("default module");

        let mut units = Vec::new();
        let context = DiscoveryContext {
            root: root.path(),
            crate_name: "dreamvm_fixture",
        };
        discover_source_unit(
            &context,
            &src.join("lib.rs"),
            &src,
            vec!["dreamvm_fixture".to_owned()],
            &mut BTreeSet::new(),
            &mut units,
        )
        .expect("discover selected fixture modules");
        let paths = units
            .into_iter()
            .map(|unit| unit.path)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            paths,
            BTreeSet::from([
                "crates/dreamvm-fixture/src/common.rs".to_owned(),
                "crates/dreamvm-fixture/src/lib.rs".to_owned(),
                "crates/dreamvm-fixture/src/selected.rs".to_owned(),
            ])
        );
    }

    #[test]
    fn exception_schema_rejects_broad_duplicate_and_incomplete_waivers() {
        let complete = r#"
            schema_version = 1
            [[exception]]
            category = "owning-term"
            path = "crates/dreamvm-fixture/src/lib.rs"
            owner = "dreamvm_fixture::struct PublicBoundary"
            ast_path = "field:value/owning-term[0]"
            construct = "Term"
            reason = "public boundary value"
        "#;
        assert_eq!(
            parse_exceptions_source(complete)
                .expect("complete exception")
                .len(),
            1
        );
        assert!(
            parse_exceptions_source(&complete.replacen(
                "path =",
                "glob = \"crates/**\"\npath =",
                1
            ))
            .expect_err("broad field")
            .contains("unknown field")
        );
        assert!(
            parse_exceptions_source(&complete.replace("reason = \"public boundary value\"", ""))
                .expect_err("missing reason")
                .contains("needs nonempty reason")
        );
        let duplicate = format!("{complete}\n{}", complete.replace("schema_version = 1", ""));
        assert!(
            parse_exceptions_source(&duplicate)
                .expect_err("duplicate exact locus")
                .contains("repeats")
        );
    }

    #[test]
    fn command_is_wired_into_cli_integrity_and_preflight() {
        let main = include_str!("main.rs");
        let justfile = include_str!("../../../justfile");
        assert!(main.contains("Some(\"check-slice-5b-census\")"));
        assert!(main.contains("\"xtask check-slice-5b-census\""));
        assert!(
            justfile.contains(
                "sweep_step \"Slice 5b census\"       'cargo xtask check-slice-5b-census'"
            )
        );
        assert!(!justfile.contains("term-heap-kernel-matrix --check-slice-5b-census"));
    }
}
