//! Source scanner for discovering `#[bif]` exports to synthesize companion `.beam` stubs.
//!
//! The scan is syntactic. It reads every `.rs` file below the given roots (skipping `target` and
//! hidden directories) and does not follow `mod` edges or Cargo targets, and it evaluates no `cfg`
//! except that items under `#[cfg(test)]` are skipped. A `#[bif]` in an unused file or behind any
//! other disabled `cfg` still gets a stub export. A `#[bif]` module must be a string literal, or
//! come from the crate's `bif_module!("name")` default, which is read from `src/lib.rs` (or
//! `src/main.rs` when there is no library).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use dreamvm_build::companion_stubs::{CompanionExportSpec, CompanionModuleInput};
use proc_macro2::TokenStream;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, ExprLit, Item, ItemFn, Lit, LitStr, Meta, MetaNameValue, Token};

/// A single `#[bif]` export discovered in a Rust source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredBifExport {
    pub module: Option<String>,
    pub name: String,
    pub arity: u32,
}

/// Collects every BEAM module name referenced by `#[bif(module = "...")]` or
/// `bif_module!("...")` across `crate_roots`. Used by build-host AOT to exclude
/// modules whose native implementations only link into the assembled target binary.
pub(crate) fn discover_all_bif_module_names(crate_roots: &[PathBuf]) -> BTreeSet<String> {
    let mut rs_files = Vec::new();
    for root in crate_roots {
        if collect_rs_files(root, &mut rs_files).is_err() {
            continue;
        }
    }
    rs_files.sort();
    rs_files.dedup();

    #[derive(Default)]
    struct CrateScan {
        default_module: Option<String>,
        main_default_module: Option<String>,
        exports: Vec<DiscoveredBifExport>,
    }
    let mut crates: BTreeMap<Option<PathBuf>, CrateScan> = BTreeMap::new();
    for path in &rs_files {
        let Ok(src) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut collector = BifExportCollector::default();
        collector.visit_file(&file);
        let crate_dir = owning_crate_dir(path);
        let scan = crates.entry(crate_dir.clone()).or_default();
        if let Some(dir) = crate_dir {
            if path == &dir.join("src/lib.rs") {
                scan.default_module = collector.stmt_module;
            } else if path == &dir.join("src/main.rs") {
                scan.main_default_module = collector.stmt_module;
            }
        }
        scan.exports.extend(collector.exports);
    }

    let mut modules = BTreeSet::new();
    for scan in crates.into_values() {
        let default_module = scan.default_module.or(scan.main_default_module);
        for exp in scan.exports {
            if let Some(mod_name) = exp.module.or_else(|| default_module.clone())
                && !mod_name.is_empty()
            {
                modules.insert(mod_name);
            }
        }
    }
    modules
}

/// Discovers companion `.beam` module inputs for every module listed in
/// `companion_modules` by scanning `crate_roots` for `#[bif]` / `bif_module!`
/// declarations.
///
/// Every requested entry produces a deterministic [`CompanionModuleInput`]
/// (with zero exports if no matching `#[bif]` was found in the scanned Rust
/// sources). Normalization skips empty entries and repeated names, so one
/// entry per distinct nonempty module name is produced. An export whose arity does not fit a
/// BEAM export (above 255) in a requested module is an error, not a dropped entry.
pub(crate) fn discover_companion_modules(
    companion_modules: &[String],
    crate_roots: &[PathBuf],
) -> Result<Vec<CompanionModuleInput>, String> {
    if companion_modules.is_empty() {
        return Ok(Vec::new());
    }

    let mut rs_files = Vec::new();
    for root in crate_roots {
        collect_rs_files(root, &mut rs_files)?;
    }
    rs_files.sort();
    rs_files.dedup();

    // A `bif_module!("name");` statement is the default module of its whole crate, wherever the
    // `#[bif]` items sit, so exports are grouped by owning crate before the default is applied.
    #[derive(Default)]
    struct CrateScan {
        default_module: Option<String>,
        main_default_module: Option<String>,
        exports: Vec<DiscoveredBifExport>,
    }
    let mut crates: BTreeMap<Option<PathBuf>, CrateScan> = BTreeMap::new();
    for path in &rs_files {
        let src = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read Rust source {}: {e}", path.display()))?;
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut collector = BifExportCollector::default();
        collector.visit_file(&file);
        if let Some(expr) = collector.unresolved_module.first() {
            return Err(format!(
                "{}: `#[bif(module = {expr})]` is not a string literal, so companion discovery cannot \
                 tell which module it belongs to; write the module name as a string literal",
                path.display()
            ));
        }
        let crate_dir = owning_crate_dir(path);
        let scan = crates.entry(crate_dir.clone()).or_default();
        if let Some(dir) = crate_dir {
            if path == &dir.join("src/lib.rs") {
                scan.default_module = collector.stmt_module;
            } else if path == &dir.join("src/main.rs") {
                scan.main_default_module = collector.stmt_module;
            }
        }
        scan.exports.extend(collector.exports);
    }
    let mut by_module: BTreeMap<String, BTreeSet<(String, u32)>> = BTreeMap::new();
    for scan in crates.into_values() {
        let default_module = scan.default_module.or(scan.main_default_module);
        for exp in scan.exports {
            if let Some(mod_name) = exp.module.or_else(|| default_module.clone()) {
                by_module
                    .entry(mod_name)
                    .or_default()
                    .insert((exp.name, exp.arity));
            }
        }
    }

    let mut seen_mods = BTreeSet::new();
    let mut out = Vec::new();
    for mod_name in companion_modules {
        if mod_name.is_empty() || !seen_mods.insert(mod_name.clone()) {
            continue;
        }
        let mut exports = Vec::new();
        for (name, arity) in by_module.get(mod_name).into_iter().flatten() {
            // The stub serializer stores arity in one byte, the BEAM arity ceiling.
            let arity = u8::try_from(*arity).map_err(|_| {
                format!(
                    "`#[bif]` export {mod_name}:{name}/{arity} has an arity above {}, which a \
                     BEAM export cannot carry; lower the arity",
                    u8::MAX
                )
            })?;
            exports.push(CompanionExportSpec {
                name: name.clone(),
                arity,
                drmt_spec: None,
            });
        }
        out.push(CompanionModuleInput {
            module: mod_name.clone(),
            exports,
            // Exports come from source text, not from a semantic check, so no verification is
            // claimed.
            spec_verified: false,
            rust_crate: None,
        });
    }
    Ok(out)
}

/// The nearest ancestor directory holding a `Cargo.toml`, which owns the file's crate.
fn owning_crate_dir(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|dir| dir.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

fn collect_rs_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "rs") {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    let entries = std::fs::read_dir(path).map_err(|e| {
        format!(
            "cannot read directory {} while looking for #[bif] exports: {e}; check the path and its permissions",
            path.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot list directory {}: {e}", path.display()))?;
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if p.is_dir() {
            if name_str == "target" || name_str.starts_with('.') {
                continue;
            }
            collect_rs_files(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
    Ok(())
}

#[derive(Default)]
struct BifExportCollector {
    /// The crate default from `bif_module!("name");`.
    stmt_module: Option<String>,
    /// The module of the enclosing `bif_module! { module: "name", ... }` block.
    scoped_module: Option<String>,
    exports: Vec<DiscoveredBifExport>,
    /// Source text of each `module = <expr>` that is not a string literal.
    unresolved_module: Vec<String>,
}

impl<'ast> Visit<'ast> for BifExportCollector {
    // `visit_macro` also sees item macros, so one hook handles every `bif_module!`.
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if m.path
            .segments
            .last()
            .is_some_and(|s| s.ident == "bif_module")
        {
            self.handle_bif_module_tokens(m.tokens.clone());
        }
        visit::visit_macro(self, m);
    }

    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        if is_cfg_test(&i.attrs) {
            return;
        }
        self.record_fn_attrs(&i.attrs, i);
        visit::visit_item_fn(self, i);
    }

    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        if !is_cfg_test(&i.attrs) {
            visit::visit_item_mod(self, i);
        }
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if !is_cfg_test(&i.attrs) {
            visit::visit_item_impl(self, i);
        }
    }
}

/// Whether an item is gated by exactly `#[cfg(test)]`.
fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.parse_args::<syn::Ident>()
                .is_ok_and(|ident| ident == "test")
    })
}

impl BifExportCollector {
    fn record_fn_attrs(&mut self, attrs: &[syn::Attribute], item_fn: &ItemFn) {
        for attr in attrs {
            if !attr
                .path()
                .segments
                .last()
                .is_some_and(|s| s.ident == "bif")
            {
                continue;
            }
            let tokens = match &attr.meta {
                syn::Meta::List(list) => list.tokens.clone(),
                syn::Meta::Path(_) => TokenStream::new(),
                syn::Meta::NameValue(_) => continue,
            };
            match parse_bif_attr(tokens, item_fn, self.scoped_module.as_deref()) {
                Some(Ok(exp)) => self.exports.push(exp),
                Some(Err(expr)) => self.unresolved_module.push(expr),
                None => {}
            }
        }
    }

    /// Reads `bif_module!("name");` (optional trailing comma) or the block form
    /// `bif_module! { module: "name", capability: "cap", <items> }`, where each header key may
    /// use `:` or `=` as in the macro's own grammar.
    fn handle_bif_module_tokens(&mut self, tokens: TokenStream) {
        let statement = |input: ParseStream| -> syn::Result<String> {
            let key = if input.peek(LitStr) {
                "module".to_owned()
            } else {
                let key: syn::Ident = input.parse()?;
                if input.peek(Token![:]) {
                    input.parse::<Token![:]>()?;
                } else {
                    input.parse::<Token![=]>()?;
                }
                key.to_string()
            };
            let value: LitStr = input.parse()?;
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
            module_name(&key, &value).ok_or_else(|| input.error("expected a module name"))
        };
        if let Ok(module) = syn::parse::Parser::parse2(statement, tokens.clone()) {
            self.stmt_module = Some(module);
            return;
        }
        let block = |input: ParseStream| -> syn::Result<(Option<String>, Vec<Item>)> {
            let mut module = None;
            while input.peek(syn::Ident) && (input.peek2(Token![:]) || input.peek2(Token![=])) {
                let key: syn::Ident = input.parse()?;
                if input.peek(Token![:]) {
                    input.parse::<Token![:]>()?;
                } else {
                    input.parse::<Token![=]>()?;
                }
                let value: LitStr = input.parse()?;
                input.parse::<Token![,]>()?;
                if let Some(name) = module_name(&key.to_string(), &value) {
                    module = Some(name);
                }
            }
            let mut items = Vec::new();
            while !input.is_empty() {
                items.push(input.parse::<Item>()?);
            }
            Ok((module, items))
        };
        if let Ok((Some(module), items)) = syn::parse::Parser::parse2(block, tokens) {
            let prev = self.scoped_module.replace(module);
            for item in &items {
                self.visit_item(item);
            }
            self.scoped_module = prev;
        }
    }
}

fn parse_bif_attr(
    tokens: TokenStream,
    item_fn: &ItemFn,
    default_module: Option<&str>,
) -> Option<Result<DiscoveredBifExport, String>> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = syn::parse::Parser::parse2(parser, tokens).ok()?;

    let mut module = default_module.map(str::to_owned);
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut raw = false;
    let mut reentrant = item_fn.sig.asyncness.is_some();
    let mut private_nif = false;
    let mut unresolved_module: Option<String> = None;

    for meta in &metas {
        match meta {
            Meta::Path(p) if p.is_ident("raw") => raw = true,
            Meta::NameValue(MetaNameValue {
                path, value: expr, ..
            }) if path.is_ident("module") && !matches!(expr, Expr::Lit(_)) => {
                unresolved_module = Some(quote_expr(expr));
            }
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Lit(ExprLit { lit, .. }),
                ..
            }) => {
                let key = path.get_ident()?.to_string();
                match key.as_str() {
                    "module" | "elixir" | "raw_module" => {
                        if let Lit::Str(s) = lit {
                            module = module_name(&key, s);
                        }
                    }
                    "name" => {
                        if let Lit::Str(s) = lit {
                            name = Some(s.value());
                        }
                    }
                    "arity" => {
                        if let Lit::Int(n) = lit {
                            arity = n.base10_parse::<u32>().ok();
                        }
                    }
                    "schedule" => {
                        if let Lit::Str(s) = lit {
                            reentrant |= matches!(s.value().as_str(), "async" | "fiber" | "thread");
                        }
                    }
                    "visibility" => {
                        if let Lit::Str(s) = lit
                            && s.value() == "private_nif"
                        {
                            private_nif = true;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if private_nif {
        return None;
    }
    if let Some(expr) = unresolved_module {
        return Some(Err(expr));
    }

    let arity = arity.or_else(|| {
        if raw {
            return None;
        }
        let params = &item_fn.sig.inputs;
        let has_context = reentrant || params.first().is_some_and(is_context_fn_arg);
        u32::try_from(params.len().checked_sub(usize::from(has_context))?).ok()
    })?;

    Some(Ok(DiscoveredBifExport {
        module,
        name: name.unwrap_or_else(|| item_fn.sig.ident.to_string()),
        arity,
    }))
}

fn quote_expr(expr: &Expr) -> String {
    match expr {
        Expr::Path(p) => p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
        _ => "<expression>".to_owned(),
    }
}

fn module_name(key: &str, value: &LitStr) -> Option<String> {
    match key {
        "module" | "raw_module" => Some(value.value()),
        "elixir" => Some(format!("Elixir.{}", value.value())),
        _ => None,
    }
}

fn is_context_fn_arg(arg: &syn::FnArg) -> bool {
    let syn::FnArg::Typed(pat_ty) = arg else {
        return true;
    };
    fn contains_ctx_ident(ty: &syn::Type) -> bool {
        match ty {
            syn::Type::Reference(r) => contains_ctx_ident(&r.elem),
            syn::Type::Path(p) => p.path.segments.last().is_some_and(|s| {
                matches!(
                    s.ident.to_string().as_str(),
                    "BifCtx" | "CoreBifEnv" | "BifEnv"
                )
            }),
            _ => false,
        }
    }
    contains_ctx_ident(&pat_ty.ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_direct_typed_and_bif_module_exports() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("lib.rs"),
            r#"
            #[bif(raw, module = "native_math", arity = 2)]
            fn add_i64(_ctx: &mut BifCtx<'_>, _args: &[BifVal<'_>]) -> BifRet<'_> { todo!() }

            #[bif(module = "native_math", name = "scale")]
            fn scale_impl(_ctx: &mut BifCtx<'_>, x: i64) -> i64 { x * 2 }

            bif_module! {
                module: "native_math",
                #[bif(raw, arity = 1)]
                fn ping(_ctx: &mut BifCtx<'_>, _args: &[BifVal<'_>]) -> BifRet<'_> { todo!() }
            }
            "#,
        )
        .unwrap();

        let modules = discover_companion_modules(
            &["native_math".to_owned(), "empty_companion".to_owned()],
            &[dir.path().to_path_buf()],
        )
        .expect("discover");

        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0].module, "native_math");
        let exports: Vec<(&str, u8)> = modules[0]
            .exports
            .iter()
            .map(|e| (e.name.as_str(), e.arity))
            .collect();
        assert_eq!(exports, vec![("add_i64", 2), ("ping", 1), ("scale", 1)]);
        assert_eq!(modules[1].module, "empty_companion");
        assert!(modules[1].exports.is_empty());
    }

    #[test]
    fn discovers_elixir_groups_and_explicit_raw_module_spellings() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("lib.rs"),
            r#"
            #[bif(elixir = "Demo.Native")]
            async fn call(_ctx: &mut ContextAlias<'_>, input: String) -> String { input }

            bif_module! {
                elixir: "Demo.Native",
                #[bif]
                fn shared(_env: &BifEnv<'_, '_>, text: &str) -> usize { text.len() }

                #[bif(raw_module = "Quoted.Erlang")]
                fn preserved() {}
            }
            "#,
        )
        .expect("write module source");
        assert_eq!(
            discover(dir.path(), "Elixir.Demo.Native").expect("discover Elixir module"),
            [("call".to_owned(), 1), ("shared".to_owned(), 1)],
        );
        assert_eq!(
            discover(dir.path(), "Quoted.Erlang").expect("discover exact atom"),
            [("preserved".to_owned(), 0)],
        );
    }

    fn discover(dir: &Path, module: &str) -> Result<Vec<(String, u8)>, String> {
        let found = discover_companion_modules(&[module.to_owned()], &[dir.to_path_buf()])?;
        Ok(found[0]
            .exports
            .iter()
            .map(|e| (e.name.clone(), e.arity))
            .collect())
    }

    #[test]
    fn accepts_trailing_comma_equals_header_and_extra_header_fields() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"c\"\n").unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            r#"
            bif_module!("stmt_mod",);

            #[bif(arity = 3)]
            fn dflt(_ctx: u8, _args: u8) {}

            bif_module! {
                module = "block_mod",
                capability: "net",
                #[bif(raw, arity = 1)]
                fn one(_ctx: &mut BifCtx<'_>, _args: &[BifVal<'_>]) -> BifRet<'_> { todo!() }
            }
            "#,
        )
        .unwrap();
        assert_eq!(
            discover(dir.path(), "block_mod").unwrap(),
            [("one".into(), 1)]
        );
        assert_eq!(
            discover(dir.path(), "stmt_mod").unwrap(),
            [("dflt".into(), 3)]
        );
    }

    #[test]
    fn crate_default_comes_from_the_library_root_not_file_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"c\"\n").unwrap();
        std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
        // `a.rs` and `bin/a.rs` sort before `lib.rs`; only `lib.rs` declares the crate default.
        std::fs::write(
            dir.path().join("src/a.rs"),
            "#[bif(arity = 2)]\nfn early(_c: u8, _a: u8) {}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/bin/a.rs"), "bif_module!(\"other\");\n").unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "bif_module!(\"dflt\");\n").unwrap();
        assert_eq!(discover(dir.path(), "dflt").unwrap(), [("early".into(), 2)]);
        assert!(discover(dir.path(), "other").unwrap().is_empty());
    }

    #[test]
    fn test_only_items_and_private_nifs_are_not_exported_or_diagnosed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            r#"
            #[bif(module = "m", arity = 1)]
            fn real(_c: u8, _a: u8) {}

            #[cfg(test)]
            #[bif(module = "m", arity = 2)]
            fn only_in_tests(_c: u8, _a: u8) {}

            #[cfg(test)]
            mod tests {
                #[bif(module = "m", arity = 3)]
                fn in_test_mod(_c: u8, _a: u8) {}
            }

            #[bif(module = crate::inventory::MOD, visibility = "private_nif", arity = 4)]
            fn hidden(_c: u8, _a: u8) {}
            "#,
        )
        .unwrap();
        assert_eq!(discover(dir.path(), "m").unwrap(), [("real".into(), 1)]);
    }

    #[test]
    fn non_literal_module_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            "#[bif(module = crate::inventory::MOD, arity = 1)]\nfn f(_c: u8, _a: u8) {}\n",
        )
        .unwrap();
        let err = discover(dir.path(), "m").unwrap_err();
        assert!(
            err.contains("crate::inventory::MOD") && err.contains("string literal"),
            "{err}"
        );
    }

    #[test]
    fn export_arity_beyond_a_beam_export_is_reported_not_dropped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            "#[bif(module = \"m\", arity = 255)]\nfn max(_c: u8, _a: u8) {}\n\
             #[bif(module = \"m\", arity = 256)]\nfn over(_c: u8, _a: u8) {}\n\
             #[bif(module = \"other\", arity = 300)]\nfn elsewhere(_c: u8, _a: u8) {}\n",
        )
        .unwrap();
        let err = discover(dir.path(), "m").unwrap_err();
        assert!(
            err.contains("m:over/256") && err.contains("above 255"),
            "{err}"
        );
        // Only requested modules are judged.
        let found =
            discover_companion_modules(&["other_requested".to_owned()], &[dir.path().into()]);
        assert!(found.unwrap()[0].exports.is_empty());
    }

    #[test]
    fn unreadable_directory_is_an_error_not_an_empty_scan() {
        let missing = Path::new("/nonexistent-dreamvm-root");
        let err =
            discover_companion_modules(&["m".to_owned()], &[missing.to_path_buf()]).unwrap_err();
        assert!(err.contains("cannot read directory"), "{err}");
    }
}
