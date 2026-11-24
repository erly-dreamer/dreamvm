//! Source scanner for discovering `#[bif]` exports to synthesize companion `.beam` stubs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use dreamvm_build::{CompanionExportSpec, CompanionModuleInput};
use proc_macro2::{TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, ExprLit, ItemFn, Lit, Meta, MetaNameValue, Token};

/// A single `#[bif]` export discovered in a Rust source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredBifExport {
    pub module: Option<String>,
    pub name: String,
    pub arity: u32,
}

/// Discovers companion `.beam` module inputs for every module listed in
/// `companion_modules` by scanning `crate_roots` for `#[bif]` / `bif_module!`
/// declarations.
///
/// Every requested entry in `companion_modules` produces a deterministic
/// [`CompanionModuleInput`] (with zero exports if no matching `#[bif]` was
/// found in the scanned Rust sources).
pub(crate) fn discover_companion_modules(
    companion_modules: &[String],
    crate_roots: &[PathBuf],
) -> Result<Vec<CompanionModuleInput>, String> {
    if companion_modules.is_empty() {
        return Ok(Vec::new());
    }

    let mut rs_files = Vec::new();
    for root in crate_roots {
        collect_rs_files(root, &mut rs_files);
    }
    rs_files.sort();
    rs_files.dedup();

    let mut by_module: BTreeMap<String, BTreeSet<(String, u32)>> = BTreeMap::new();
    for path in &rs_files {
        let src = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read Rust source {}: {e}", path.display()))?;
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut collector = BifExportCollector::default();
        collector.visit_file(&file);
        for exp in collector.exports {
            if let Some(mod_name) = exp.module {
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
        let exports = by_module
            .get(mod_name)
            .into_iter()
            .flatten()
            .filter_map(|(name, arity)| {
                u8::try_from(*arity)
                    .ok()
                    .map(|arity_u8| CompanionExportSpec {
                        name: name.clone(),
                        arity: arity_u8,
                        drmt_spec: None,
                    })
            })
            .collect();
        out.push(CompanionModuleInput {
            module: mod_name.clone(),
            exports,
            spec_verified: true,
            rust_crate: None,
        });
    }
    Ok(out)
}

fn collect_rs_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "rs") {
            out.push(path.to_path_buf());
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if p.is_dir() {
            if matches!(name_str.as_ref(), "target" | ".git" | ".dreamvm")
                || name_str.starts_with('.')
            {
                continue;
            }
            collect_rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

#[derive(Default)]
struct BifExportCollector {
    stmt_module: Option<String>,
    scoped_module: Option<String>,
    exports: Vec<DiscoveredBifExport>,
}

impl<'ast> Visit<'ast> for BifExportCollector {
    fn visit_item_macro(&mut self, i: &'ast syn::ItemMacro) {
        if i.mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "bif_module")
        {
            self.handle_bif_module_tokens(i.mac.tokens.clone());
        }
        visit::visit_item_macro(self, i);
    }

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
        self.record_fn_attrs(&i.attrs, i);
        visit::visit_item_fn(self, i);
    }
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
            let syn::Meta::List(list) = &attr.meta else {
                continue;
            };
            if let Some(exp) = parse_bif_attr(
                list.tokens.clone(),
                item_fn,
                self.scoped_module
                    .as_deref()
                    .or(self.stmt_module.as_deref()),
            ) {
                self.exports.push(exp);
            }
        }
    }

    fn handle_bif_module_tokens(&mut self, tokens: TokenStream) {
        let tt_vec: Vec<TokenTree> = tokens.clone().into_iter().collect();
        // Statement form: `bif_module!("my_mod");` -> single string literal token.
        if let [TokenTree::Literal(lit)] = tt_vec.as_slice()
            && let Ok(Lit::Str(s)) = syn::parse2::<Lit>(TokenTree::Literal(lit.clone()).into())
        {
            self.stmt_module = Some(s.value());
            return;
        }
        // Block form: `bif_module! { module: "my_mod", fn ... }`
        let mut idx = 0;
        let mut block_mod: Option<String> = None;
        while idx + 2 < tt_vec.len() {
            if let TokenTree::Ident(id) = &tt_vec[idx]
                && id == "module"
                && matches!(&tt_vec[idx + 1], TokenTree::Punct(p) if p.as_char() == ':')
                && let TokenTree::Literal(lit) = &tt_vec[idx + 2]
                && let Ok(Lit::Str(s)) = syn::parse2::<Lit>(TokenTree::Literal(lit.clone()).into())
            {
                block_mod = Some(s.value());
                idx += 3;
                if matches!(tt_vec.get(idx), Some(TokenTree::Punct(p)) if p.as_char() == ',') {
                    idx += 1;
                }
                break;
            }
            idx += 1;
        }
        if let Some(mod_name) = block_mod {
            let rest: TokenStream = tt_vec[idx..].iter().cloned().collect();
            if let Ok(file) = syn::parse2::<syn::File>(rest) {
                let prev = self.scoped_module.replace(mod_name);
                self.visit_file(&file);
                self.scoped_module = prev;
            }
        }
    }
}

fn parse_bif_attr(
    tokens: TokenStream,
    item_fn: &ItemFn,
    default_module: Option<&str>,
) -> Option<DiscoveredBifExport> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = syn::parse::Parser::parse2(parser, tokens).ok()?;

    let mut module = default_module.map(str::to_owned);
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut typed = false;
    let mut private_nif = false;

    for meta in &metas {
        match meta {
            Meta::Path(p) if p.is_ident("typed") => typed = true,
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Lit(ExprLit { lit, .. }),
                ..
            }) => {
                let key = path.get_ident()?.to_string();
                match key.as_str() {
                    "module" => {
                        if let Lit::Str(s) = lit {
                            module = Some(s.value());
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
                    "typed" => {
                        if let Lit::Bool(b) = lit {
                            typed = b.value();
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

    let arity = arity.or_else(|| {
        if !typed {
            return None;
        }
        // For `#[bif(typed)]`, parameters after optional `BifCtx` / `ProcessHandle` map 1:1 to BEAM args.
        let count = item_fn
            .sig
            .inputs
            .iter()
            .filter(|arg| !is_context_fn_arg(arg))
            .count();
        u32::try_from(count).ok()
    })?;

    Some(DiscoveredBifExport {
        module,
        name: name.unwrap_or_else(|| item_fn.sig.ident.to_string()),
        arity,
    })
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
                    "BifCtx" | "CoreBifEnv" | "ProcessHandle"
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
            #[bif(module = "native_math", arity = 2)]
            fn add_i64(_ctx: &mut BifCtx<'_>, _args: &[BifVal<'_>]) -> BifRet<'_> { todo!() }

            #[bif(module = "native_math", name = "scale", typed)]
            fn scale_impl(_ctx: &mut BifCtx<'_>, x: i64) -> i64 { x * 2 }

            bif_module! {
                module: "native_math",
                #[bif(arity = 1)]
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
}
