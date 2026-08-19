//! `cargo xtask check-facade-aliases` -- the Rustler shim's hidden generated
//! ABI must export every name the macros emit through it.
//!
//! ## Why this exists
//!
//! A Rustler crate depends on `rustler` and nothing else. It cannot name
//! DREAM's component crates, so `dreamvm-rustler-shim`'s `#[doc(hidden)] pub
//! mod __private` is the entire bridge: `#[nif]`, `init!`, and
//! `#[resource_impl]` emit `::rustler::__private::<alias>::<Item>` directly,
//! and the `#[bif]` those lower to has every `::dreamvm_*::` path rewritten to
//! the same place by `rewrite_runtime_paths` in `dreamvm-bif-macro`.
//!
//! The shim's aliases are hand-written `pub use` lists, one item at a time. So
//! adding a name to a component crate and emitting it from a macro is a
//! two-file change where only one file is obviously involved, and the missing
//! half breaks nothing that any ordinary build compiles. The one preflight
//! stage that does compile a Rustler crate through this path had been running
//! on a stale assembly lock, so `BifVisibility` went missing from the `error`
//! alias for five days while every ported Rustler NIF failed with 21
//! instances of `error[E0433]: cannot find BifVisibility in error`.
//!
//! The shim's own trybuild UI suite is not the safety net it looks like. It
//! compiles `#[rustler::nif]` fixtures and it runs in `just gate`, but the
//! `rustler-tests` crate trybuild generates carries `dreamvm-bif-traits` and
//! every other component crate as a direct dependency, which trips
//! `rewrite_for_sdk_facade`'s early return. Those fixtures resolve
//! `::dreamvm_error::BifVisibility` straight against the real crate and never
//! reach `__private` at all. A real ported NIF crate has only `rustler`, so
//! the bridge they skip is the only route it has.
//!
//! This check is that missing half, at integrity-tier cost: it reads five
//! source files and compiles nothing.
//!
//! ## The invariant
//!
//! **One-directional: everything emitted must be exported; not everything
//! exported need be emitted.** The aliases are deliberately a subset of the
//! crates they mirror -- the module doc calls them "not a second public route
//! into DREAM's implementation crates" -- so requiring the alias to mirror the
//! crate would be both wrong and noisy. This check enforces only the direction
//! the shim's own doc comment already claims: each alias contains the items
//! emitted by `#[nif]`, `init!`, `#[resource_impl]`, or the resulting
//! Rustler-authored `#[bif]`.
//!
//! ## Why the shim and not `dreamvm-native`
//!
//! `dreamvm-native`'s `__private` re-exports whole crates (`pub use
//! dreamvm_error as error;`), so it is structurally immune at item level: a
//! new name in a component crate is reachable through it the moment it exists.
//! Only the shim enumerates items by hand. The check follows the fragility,
//! not the pattern.
//!
//! ## What it reads
//!
//! - `dreamvm-bif-macro`: every absolute `::<crate>::...` path in its non-test
//!   source, with the crate swapped for its alias exactly as
//!   `rewrite_runtime_paths` does it. The map comes from the macro's own
//!   `facade_alias`, so adding a crate there immediately demands the matching
//!   alias module.
//! - `dreamvm-rustler-macros`: every `::rustler::__private::...` path, which
//!   reaches the same aliases without passing through the rewrite.
//! - `dreamvm-rustler-shim` itself: the `$crate::__private::...` paths its
//!   `macro_rules!` bodies expand into a user crate.
//!
//! Each path is then resolved to the **one** name it needs, by descending only
//! as far as the shim's own module tree goes. `error::BifVisibility::Public`
//! requires `BifVisibility` from `__private::error`, because `Public` is a
//! variant and not an export; `resources::cancel::CancelToken` requires
//! `CancelToken` from `__private::resources::cancel`, because that nested
//! module does exist.
//!
//! Comments, string literals, and `#[cfg(test)]` modules are excluded, because
//! all three carry paths that no expansion emits (the macro's own rewrite test
//! names `::dreamvm_bif_erlang::BIF_REGISTRY`, which is not part of the ABI).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const BIF_MACRO: &str = "crates/dreamvm-bif-macro/src";
const RUSTLER_MACROS: &str = "crates/dreamvm-rustler-macros/src";
const SHIM: &str = "crates/dreamvm-rustler-shim/src/lib.rs";

/// A `#[bif]` arm no supported Rustler crate can select, and the pin in
/// `dreamvm-rustler-macros` that makes it unreachable.
///
/// The `#[bif]` macro serves both authoring surfaces, so scanning it whole
/// over-approximates what a Rustler expansion can reach. Excluding those arms
/// is correct only for as long as the lowering keeps pinning them shut, so
/// every row names the pin rather than merely asserting "unreachable", and the
/// check fails if the pin moves. Then the exclusion has expired and the name
/// belongs in the alias.
///
/// The backstop for everything excluded here is the ported-NIF preflight
/// stage, which compiles a real Rustler crate through the shim.
struct Excluded {
    /// Alias module the name would live in.
    alias: &'static str,
    /// Name the `#[bif]` macro can emit but no `#[nif]` lowering reaches.
    item: &'static str,
    /// Why that arm is unreachable, in terms of `pin`.
    reason: &'static str,
    /// Literal that must still be present in the lowering for `reason` to
    /// hold.
    pin: &'static str,
    /// Whether `pin` must be present or absent.
    pin_present: bool,
}

const EXCLUDED: &[Excluded] = &[
    Excluded {
        alias: "error",
        item: "BifCostFn",
        reason: "the dynamic `len(argN)` cost arm; the `#[nif]` lowering pins a \
                 constant cost, which folds to a `u32` instead of a callback",
        pin: "quote! { cost = 1 }",
        pin_present: true,
    },
    Excluded {
        alias: "error",
        item: "bif_cost_term_len",
        reason: "lowered only by the `len(argN)` cost expression, which the \
                 constant cost the `#[nif]` lowering pins can never contain",
        pin: "quote! { cost = 1 }",
        pin_present: true,
    },
    Excluded {
        alias: "nif",
        item: "DecodeRef",
        reason: "the borrowed typed-argument arm; the `#[nif]` lowering \
                 rewrites every normal parameter to `&Term` (which decodes by \
                 borrow, not by codec) and every dirty parameter to \
                 `OwnedTerm` (which is owned, so it takes `Decode`)",
        pin: "&::rustler::__private::term::Term",
        pin_present: true,
    },
    Excluded {
        alias: "nif",
        item: "native_argument_decode_exception",
        reason: "detailed decode diagnostics, gated on `authoring_surface == \
                 DreamBif`; the `#[nif]` lowering pins the Rustler authoring \
                 surface, which keeps upstream's own error shape",
        pin: "__dreamvm_authoring = \"rustler\"",
        pin_present: true,
    },
    Excluded {
        alias: "process",
        item: "ProcessBifRegistration",
        reason: "the `wants_process = true` registration pole; the `#[nif]` \
                 lowering never requests the process, and the shim has no \
                 `process` alias module at all",
        pin: "wants_process",
        pin_present: false,
    },
];

/// One name a macro expansion needs from the shim's `__private`.
struct Requirement {
    /// Alias module, or empty for an item directly under `__private`.
    alias: String,
    item: String,
    site: String,
}

/// Entry point for `cargo xtask check-facade-aliases`.
pub fn cmd_check_facade_aliases() -> Result<(), String> {
    let root = workspace_root()?;
    let exports = shim_exports(&root.join(SHIM))?;
    let lowering = read(&root.join(RUSTLER_MACROS).join("lib.rs"))?;

    let mut errors: Vec<String> = Vec::new();
    check_exclusion_pins(&lowering, &mut errors);

    let requirements = collect_requirements(&root, &exports)?;

    // Group by the missing name: one absent re-export is emitted from many
    // sites, and a reader needs the name and one example, not every line.
    let mut missing: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for requirement in &requirements {
        if matches!(
            exports.lookup(&requirement.alias, &requirement.item),
            Lookup::Present
        ) {
            continue;
        }
        missing
            .entry((requirement.alias.as_str(), requirement.item.as_str()))
            .or_default()
            .push(&requirement.site);
    }

    for ((alias, item), sites) in &missing {
        let module = if alias.is_empty() {
            "__private".to_string()
        } else {
            format!("__private::{alias}")
        };
        errors.push(format!(
            "`{module}::{item}` -- {module} does not export `{item}`; add it \
             there in {SHIM}\n    emitted from {}",
            sites_summary(sites)
        ));
    }

    if errors.is_empty() {
        eprintln!(
            "check-facade-aliases: ok ({} generated paths across \
             {} alias modules; {} documented exclusions)",
            requirements.len(),
            exports.aliases().count(),
            EXCLUDED.len()
        );
        return Ok(());
    }

    let mut report = String::from(
        "check-facade-aliases: the Rustler shim's generated ABI is missing \
         names the macros emit.\n\nA Rustler crate reaches DREAM only through \
         `rustler::__private`, so each of these is a compile error in every \
         ported NIF crate and in nothing else:\n\n",
    );
    for error in &errors {
        report.push_str("  - ");
        report.push_str(error);
        report.push('\n');
    }
    Err(report)
}

/// Name the first few emitting sites, then say how many more there are.
fn sites_summary(sites: &[&str]) -> String {
    const SHOWN: usize = 3;
    let head = sites
        .iter()
        .take(SHOWN)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match sites.len().saturating_sub(SHOWN) {
        0 => head,
        1 => format!("{head} and 1 more site"),
        rest => format!("{head} and {rest} more sites"),
    }
}

/// Fail when a documented exclusion's justification no longer holds.
fn check_exclusion_pins(lowering: &str, errors: &mut Vec<String>) {
    for excluded in EXCLUDED {
        if lowering.contains(excluded.pin) == excluded.pin_present {
            continue;
        }
        let state = if excluded.pin_present {
            "no longer contains"
        } else {
            "now contains"
        };
        errors.push(format!(
            "{RUSTLER_MACROS}/lib.rs {state} `{}`, so the exclusion of \
             `__private::{}::{}` has expired.\n    It was excluded because {}. \
             Re-derive that argument or drop the row from `EXCLUDED` and \
             export the name.",
            excluded.pin, excluded.alias, excluded.item, excluded.reason
        ));
    }
}

// ---------------------------------------------------------------------------
// Requirements: what the macros emit
// ---------------------------------------------------------------------------

fn collect_requirements(root: &Path, exports: &Exports) -> Result<Vec<Requirement>, String> {
    let mut requirements = Vec::new();

    // `#[bif]` emits component-crate paths; `rewrite_runtime_paths` swaps the
    // crate for its alias and leaves the rest of the path alone.
    let bif_macro = root.join(BIF_MACRO);
    let alias_map = facade_alias_map(&read(&bif_macro.join("lib.rs"))?)?;
    for file in rust_sources(&bif_macro)? {
        let code = code_only(&read(&file)?);
        for (line, segments) in scan_absolute_paths(&code) {
            let Some(alias) = segments.first().and_then(|c| alias_map.get(c.as_str())) else {
                continue;
            };
            let mut rewritten = vec![alias.clone()];
            rewritten.extend_from_slice(&segments[1..]);
            if is_excluded(&rewritten) {
                continue;
            }
            requirements.extend(requirement(exports, &rewritten, || site(root, &file, line)));
        }
    }

    // The shim's own `macro_rules!` bodies expand in the user crate, so their
    // `$crate::__private::` paths are generated ABI too.
    let direct: [(PathBuf, &[&str]); 2] = [
        (root.join(SHIM), &[DOLLAR_CRATE_SEGMENT, "__private"]),
        (
            root.join(RUSTLER_MACROS).join("lib.rs"),
            &["rustler", "__private"],
        ),
    ];
    for (file, prefix) in direct {
        let code = code_only(&read(&file)?);
        for (line, segments) in scan_absolute_paths(&code) {
            if segments.len() <= prefix.len()
                || !segments.iter().zip(prefix).all(|(had, want)| had == want)
            {
                continue;
            }
            let tail = &segments[prefix.len()..];
            if is_excluded(tail) {
                continue;
            }
            requirements.extend(requirement(exports, tail, || site(root, &file, line)));
        }
    }

    Ok(requirements)
}

/// Whether an emitted path names a documented exclusion.
///
/// Matched against the path as emitted, not against where the shim's current
/// module tree happens to stop: `process::ProcessBifRegistration` is excluded
/// precisely because there is no `process` alias module to descend into.
fn is_excluded(path: &[String]) -> bool {
    EXCLUDED.iter().any(|excluded| {
        path.first().is_some_and(|alias| alias == excluded.alias)
            && path.get(1).is_some_and(|item| item == excluded.item)
    })
}

/// Resolve one emitted path under `__private` to the single name it needs.
///
/// Descends as far as the shim's own module tree goes, so
/// `resources::cancel::CancelToken` requires `CancelToken` from
/// `__private::resources::cancel` rather than stopping at `cancel`. Anything
/// past the deepest module is the item and whatever it owns:
/// `NifReturnable::into_returned` names a trait and one of its methods, and
/// only the trait is an export.
fn requirement(
    exports: &Exports,
    path: &[String],
    site: impl FnOnce() -> String,
) -> Option<Requirement> {
    let mut alias = String::new();
    for (index, segment) in path.iter().enumerate() {
        let deeper = if alias.is_empty() {
            segment.clone()
        } else {
            format!("{alias}::{segment}")
        };
        if index + 1 < path.len() && exports.is_module(&deeper) {
            alias = deeper;
            continue;
        }
        return Some(Requirement {
            alias,
            item: segment.clone(),
            site: site(),
        });
    }
    None
}

/// Read `dreamvm-bif-macro`'s own crate-to-alias table.
///
/// Parsed rather than duplicated so a new crate in `facade_alias` immediately
/// demands its alias module instead of being silently unscanned.
fn facade_alias_map(source: &str) -> Result<BTreeMap<String, String>, String> {
    let file = syn::parse_file(source).map_err(|e| format!("parsing {BIF_MACRO}/lib.rs: {e}"))?;
    let arms = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Fn(f) if f.sig.ident == "facade_alias" => Some(&f.block.stmts),
            _ => None,
        })
        .and_then(|stmts| {
            stmts.iter().find_map(|stmt| match stmt {
                syn::Stmt::Expr(syn::Expr::Match(m), _) => Some(&m.arms),
                _ => None,
            })
        })
        .ok_or_else(|| format!("could not find the `facade_alias` match in {BIF_MACRO}/lib.rs"))?;

    let mut map = BTreeMap::new();
    for arm in arms {
        let syn::Pat::Lit(pattern) = &arm.pat else {
            continue;
        };
        let syn::Lit::Str(crate_name) = &pattern.lit else {
            continue;
        };
        let syn::Expr::Call(call) = &*arm.body else {
            continue;
        };
        let Some(syn::Expr::Lit(alias)) = call.args.first() else {
            continue;
        };
        let syn::Lit::Str(alias) = &alias.lit else {
            continue;
        };
        map.insert(crate_name.value(), alias.value());
    }

    if map.is_empty() {
        return Err(format!(
            "parsed zero rows from `facade_alias` in {BIF_MACRO}/lib.rs; the \
             table moved and this check is scanning nothing"
        ));
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Exports: what the shim's `__private` offers
// ---------------------------------------------------------------------------

/// Every public name under the shim's `__private`, keyed by alias module.
///
/// The empty key holds items directly under `__private`.
struct Exports {
    modules: BTreeMap<String, BTreeSet<String>>,
}

enum Lookup {
    Present,
    Missing,
}

/// A `pub use ...::*` makes its module unverifiable rather than empty.
const GLOB: &str = "*";

impl Exports {
    fn is_module(&self, path: &str) -> bool {
        self.modules.contains_key(path)
    }

    /// The alias modules directly under `__private`. Their own submodules are
    /// part of an alias, not aliases of their own.
    fn aliases(&self) -> impl Iterator<Item = &String> {
        self.modules
            .keys()
            .filter(|name| !name.is_empty() && !name.contains("::"))
    }

    fn lookup(&self, alias: &str, item: &str) -> Lookup {
        let names = self
            .modules
            .get(alias)
            .expect("`requirement` only names modules this map already holds");
        if names.contains(item) || names.contains(GLOB) {
            Lookup::Present
        } else {
            Lookup::Missing
        }
    }
}

fn shim_exports(path: &Path) -> Result<Exports, String> {
    let file = syn::parse_file(&read(path)?).map_err(|e| format!("parsing {SHIM}: {e}"))?;
    let private = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(m) if m.ident == "__private" => m.content.as_ref(),
            _ => None,
        })
        .ok_or_else(|| format!("could not find `pub mod __private` in {SHIM}"))?;

    let mut modules = BTreeMap::new();
    collect_module(&private.1, "", &mut modules);
    Ok(Exports { modules })
}

fn collect_module(
    items: &[syn::Item],
    path: &str,
    modules: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let mut names = BTreeSet::new();
    for item in items {
        match item {
            syn::Item::Use(u) if is_public(&u.vis) => flatten_use(&u.tree, &mut names),
            syn::Item::Mod(m) if is_public(&m.vis) => {
                names.insert(m.ident.to_string());
            }
            syn::Item::Fn(f) if is_public(&f.vis) => {
                names.insert(f.sig.ident.to_string());
            }
            syn::Item::Const(c) if is_public(&c.vis) => {
                names.insert(c.ident.to_string());
            }
            syn::Item::Static(s) if is_public(&s.vis) => {
                names.insert(s.ident.to_string());
            }
            syn::Item::Struct(s) if is_public(&s.vis) => {
                names.insert(s.ident.to_string());
            }
            syn::Item::Enum(e) if is_public(&e.vis) => {
                names.insert(e.ident.to_string());
            }
            syn::Item::Type(t) if is_public(&t.vis) => {
                names.insert(t.ident.to_string());
            }
            syn::Item::Trait(t) if is_public(&t.vis) => {
                names.insert(t.ident.to_string());
            }
            _ => {}
        }
    }
    modules.insert(path.to_string(), names);

    for item in items {
        if let syn::Item::Mod(m) = item
            && is_public(&m.vis)
            && let Some((_, inner)) = &m.content
        {
            let child = if path.is_empty() {
                m.ident.to_string()
            } else {
                format!("{path}::{}", m.ident)
            };
            collect_module(inner, &child, modules);
        }
    }
}

fn is_public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

fn flatten_use(tree: &syn::UseTree, names: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Path(p) => flatten_use(&p.tree, names),
        syn::UseTree::Group(g) => {
            for item in &g.items {
                flatten_use(item, names);
            }
        }
        syn::UseTree::Name(n) => {
            names.insert(n.ident.to_string());
        }
        syn::UseTree::Rename(r) => {
            if r.rename != "_" {
                names.insert(r.rename.to_string());
            }
        }
        syn::UseTree::Glob(_) => {
            names.insert(GLOB.to_string());
        }
    }
}

// ---------------------------------------------------------------------------
// Source scanning
// ---------------------------------------------------------------------------

/// Blank every comment, string, char literal, and `#[cfg(test)]` module,
/// preserving byte offsets and line breaks so the remainder still reports
/// honest line numbers.
///
/// All four carry paths no expansion emits: the rewrite unit test names
/// `::dreamvm_bif_erlang::BIF_REGISTRY`, and a doc comment above the
/// registration arms names `::dreamvm_process::ProcessBifRegistration`.
fn code_only(source: &str) -> String {
    /// Blank a span but keep its line breaks, so a multi-line comment or
    /// string does not shift every line number below it.
    fn keep_newlines(out: &mut [u8], bytes: &[u8], from: usize, to: usize) {
        for (index, byte) in bytes.iter().enumerate().take(to).skip(from) {
            if *byte == b'\n' {
                out[index] = b'\n';
            }
        }
    }

    let bytes = source.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                out[i] = b'\n';
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = source[i..].find('\n').map_or(bytes.len(), |n| i + n);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                let mut depth = 1;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                keep_newlines(&mut out, bytes, start, i);
            }
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#')) => {
                let start = i;
                i += 1;
                let hashes = {
                    let from = i;
                    while bytes.get(i) == Some(&b'#') {
                        i += 1;
                    }
                    i - from
                };
                if bytes.get(i) != Some(&b'"') {
                    // `r` began an identifier, not a raw string.
                    out[start] = b'r';
                    i = start + 1;
                    continue;
                }
                i += 1;
                let terminator = format!("\"{}", "#".repeat(hashes));
                i = source[i..]
                    .find(&terminator)
                    .map_or(bytes.len(), |n| i + n + terminator.len());
                keep_newlines(&mut out, bytes, start, i);
            }
            b'"' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                keep_newlines(&mut out, bytes, start, i);
            }
            b'\'' => {
                // A char literal, or a lifetime. `'a'` closes; `'a` does not.
                // `'\u{10FFFF}'` is the longest a char literal can be, so a
                // quote further away than that closes something else.
                const LONGEST_CHAR_LITERAL: usize = 12;
                let closes = if bytes.get(i + 1) == Some(&b'\\') {
                    source[i + 1..]
                        .find('\'')
                        .map(|n| i + 1 + n + 1)
                        .filter(|end| end - i <= LONGEST_CHAR_LITERAL)
                } else {
                    source[i + 1..]
                        .chars()
                        .next()
                        .map(|c| i + 1 + c.len_utf8())
                        .filter(|end| bytes.get(*end) == Some(&b'\''))
                        .map(|end| end + 1)
                };
                match closes {
                    Some(end) => i = end,
                    None => {
                        out[i] = b'\'';
                        i += 1;
                    }
                }
            }
            byte => {
                out[i] = byte;
                i += 1;
            }
        }
    }

    let mut code = String::from_utf8(out)
        .expect("blanking replaces whole literals and comments, so boundaries hold");
    blank_test_modules(&mut code);
    code
}

/// Blank the body of every `#[cfg(test)]` module in already-blanked code.
fn blank_test_modules(code: &mut String) {
    const MARKER: &str = "#[cfg(test)]";
    let mut from = 0;
    while let Some(offset) = code[from..].find(MARKER) {
        let start = from + offset;
        from = start + MARKER.len();
        // `#[cfg(test)]` also guards `use` and `fn` items; only a module has a
        // body worth blanking, and only a module reaches `{` before `;`.
        let bytes = code.as_bytes();
        let mut i = from;
        while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b';' {
            i += 1;
        }
        if bytes.get(i) != Some(&b'{') {
            continue;
        }
        let mut depth = 0;
        let end = loop {
            match bytes.get(i) {
                Some(b'{') => depth += 1,
                Some(b'}') => {
                    depth -= 1;
                    if depth == 0 {
                        break i + 1;
                    }
                }
                Some(_) => {}
                None => break bytes.len(),
            }
            i += 1;
        };
        // Safe on a char boundary: everything here is ASCII structure.
        let blanked: String = code[from..end]
            .chars()
            .map(|c| if c == '\n' { '\n' } else { ' ' })
            .collect();
        code.replace_range(from..end, &blanked);
        from = end;
    }
}

/// Every absolute path in already-blanked code, as `(line, segments)`.
///
/// Absolute only: a leading `::` (or `$crate::`) is what makes a generated
/// path resolve in a consumer crate, and it is what the rewrite emits.
fn scan_absolute_paths(code: &str) -> Vec<(usize, Vec<String>)> {
    // `::rustler::__private::resources::cancel::CancelToken` is the deepest
    // shape the shim's module tree can produce.
    const MAX_SEGMENTS: usize = 5;
    const DOLLAR_CRATE: &[u8] = b"$crate";
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    let mut line = 1;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        // Compared as bytes throughout: `i` walks one byte at a time and these
        // sources do carry multi-byte characters, so slicing `code` at an
        // arbitrary `i` would panic on a character boundary.
        let dollar_crate = bytes[i..].starts_with(DOLLAR_CRATE);
        let start = if bytes[i] == b':' && bytes.get(i + 1) == Some(&b':') {
            // `a::b` continues a path; `dyn ::a::b`, `&::a::b`, and `(::a::b`
            // start one. The separator is the space, not the token class: a
            // keyword such as `dyn` or `as` reads as an identifier here, and
            // rustfmt never puts a space inside `a::b`.
            match i.checked_sub(1).map(|prev| bytes[prev]) {
                Some(b) if is_ident_byte(b) || b == b':' => None,
                _ => Some(i + 2),
            }
        } else if dollar_crate {
            let after = skip_space(bytes, i + DOLLAR_CRATE.len());
            (bytes.get(after) == Some(&b':') && bytes.get(after + 1) == Some(&b':'))
                .then_some(after + 2)
        } else {
            None
        };

        let Some(mut cursor) = start else {
            i += 1;
            continue;
        };
        let mut segments = Vec::new();
        if dollar_crate {
            segments.push(DOLLAR_CRATE_SEGMENT.to_string());
        }
        loop {
            cursor = skip_space(bytes, cursor);
            let from = cursor;
            while cursor < bytes.len() && is_ident_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor == from {
                break;
            }
            segments.push(String::from_utf8_lossy(&bytes[from..cursor]).into_owned());
            if segments.len() == MAX_SEGMENTS {
                break;
            }
            let next = skip_space(bytes, cursor);
            if bytes.get(next) == Some(&b':') && bytes.get(next + 1) == Some(&b':') {
                cursor = next + 2;
            } else {
                break;
            }
        }
        if !segments.is_empty() {
            found.push((line, segments));
        }
        line += bytes[i..cursor].iter().filter(|b| **b == b'\n').count();
        i = cursor;
    }

    found
}

/// How `$crate` appears in a scanned path, so a caller can strip it as a
/// prefix like any other segment.
const DOLLAR_CRATE_SEGMENT: &str = "$crate";

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_space(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

// ---------------------------------------------------------------------------
// Plumbing
// ---------------------------------------------------------------------------

fn site(root: &Path, file: &Path, line: usize) -> String {
    let shown = file.strip_prefix(root).unwrap_or(file);
    format!("{}:{line}", shown.display())
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))
}

fn rust_sources(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    Ok(files)
}

/// Locate the workspace root by searching upward from the xtask manifest.
fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exports_of(source: &str) -> Exports {
        let file = syn::parse_file(source).expect("test shim parses");
        let private = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(m) if m.ident == "__private" => m.content.as_ref(),
                _ => None,
            })
            .expect("test shim has __private");
        let mut modules = BTreeMap::new();
        collect_module(&private.1, "", &mut modules);
        Exports { modules }
    }

    // -----------------------------------------------------------------------
    // What the shim exports
    // -----------------------------------------------------------------------

    /// An alias module's `pub use` list, its nested modules, and the items
    /// directly under `__private` are all exports.
    #[test]
    fn alias_lists_nested_modules_and_root_items_are_all_exports() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub fn atom_from_name(name: &str) {}
                pub use dreamvm_bif_macro::bif;
                pub mod error {
                    pub use dreamvm_error::{Exception, NativeOutcome};
                }
                pub mod resources {
                    pub use dreamvm_resources::CaughtDispatch;
                    pub mod cancel {
                        pub use dreamvm_resources::cancel::CancelToken;
                    }
                }
            }
            "#,
        );

        assert!(matches!(
            exports.lookup("", "atom_from_name"),
            Lookup::Present
        ));
        assert!(matches!(exports.lookup("", "bif"), Lookup::Present));
        assert!(matches!(
            exports.lookup("error", "Exception"),
            Lookup::Present
        ));
        assert!(matches!(
            exports.lookup("resources", "cancel"),
            Lookup::Present
        ));
        assert!(matches!(
            exports.lookup("resources::cancel", "CancelToken"),
            Lookup::Present
        ));
        assert!(exports.is_module("error"));
        assert!(exports.is_module("resources::cancel"));
        assert!(!exports.is_module("bif"));
    }

    /// The defect this check exists for: one name short in one `pub use`.
    #[test]
    fn a_name_missing_from_an_alias_list_is_missing_not_present() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub mod error {
                    pub use dreamvm_error::{BifRegistration, Exception};
                }
            }
            "#,
        );

        assert!(matches!(
            exports.lookup("error", "BifRegistration"),
            Lookup::Present
        ));
        assert!(matches!(
            exports.lookup("error", "BifVisibility"),
            Lookup::Missing
        ));
    }

    /// A path descends as far as the shim's own module tree goes, so a nested
    /// alias is checked for its contents and not merely for its name.
    #[test]
    fn a_nested_alias_module_is_descended_into() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub mod resources {
                    pub mod cancel {
                        pub use dreamvm_resources::cancel::CancelToken;
                    }
                }
            }
            "#,
        );
        let path = |segments: &[&str]| {
            let owned: Vec<String> = segments.iter().map(|s| (*s).to_string()).collect();
            let requirement = requirement(&exports, &owned, || "site".to_string())
                .expect("a non-empty path resolves");
            (requirement.alias, requirement.item)
        };

        assert_eq!(
            path(&["resources", "cancel", "CancelToken"]),
            ("resources::cancel".to_string(), "CancelToken".to_string()),
        );
        assert_eq!(
            path(&["resources", "cancel", "Missing"]),
            ("resources::cancel".to_string(), "Missing".to_string()),
        );
    }

    /// Whatever an item owns is the item's business, not the alias's.
    ///
    /// `__private::NifReturnable::into_returned` names a trait and one of its
    /// methods; only the trait is an export of `__private`.
    #[test]
    fn a_path_stops_at_the_first_segment_that_is_not_a_module() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub use super::NifReturnable;
            }
            "#,
        );
        let owned: Vec<String> = ["NifReturnable", "into_returned"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();

        let requirement = requirement(&exports, &owned, || "site".to_string()).expect("resolves");

        assert_eq!(requirement.alias, "");
        assert_eq!(requirement.item, "NifReturnable");
    }

    /// An exclusion matches the path as EMITTED. `process::ProcessBifRegistration`
    /// is excluded precisely because there is no `process` module to descend
    /// into, so resolving it first would look nothing like the row.
    #[test]
    fn exclusions_match_the_emitted_path_not_the_resolved_one() {
        let emitted = |segments: &[&str]| {
            is_excluded(
                &segments
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
            )
        };

        assert!(emitted(&["process", "ProcessBifRegistration"]));
        assert!(emitted(&["error", "BifCostFn"]));
        assert!(!emitted(&["error", "BifVisibility"]));
        assert!(!emitted(&["process"]));
    }

    /// A private `use` re-exports nothing, so it satisfies nothing.
    #[test]
    fn a_private_use_is_not_an_export() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub mod error {
                    use dreamvm_error::Exception;
                }
            }
            "#,
        );

        assert!(matches!(
            exports.lookup("error", "Exception"),
            Lookup::Missing
        ));
    }

    /// A glob makes a module unverifiable rather than empty; do not invent
    /// failures for it.
    #[test]
    fn a_glob_reexport_satisfies_any_lookup_in_that_module() {
        let exports = exports_of(
            r#"
            pub mod __private {
                pub mod error {
                    pub use dreamvm_error::*;
                }
            }
            "#,
        );

        assert!(matches!(
            exports.lookup("error", "AnythingAtAll"),
            Lookup::Present
        ));
    }

    // -----------------------------------------------------------------------
    // What counts as emitted
    // -----------------------------------------------------------------------

    /// The scanner keeps the whole path so `requirement` can resolve it.
    ///
    /// It must not stop at the crate: `::dreamvm_error::BifVisibility::Public`
    /// carries three segments, and only after descending the shim's modules is
    /// `BifVisibility` known to be the name and `Public` a variant of it.
    #[test]
    fn a_path_is_scanned_whole_rather_than_truncated_at_the_crate() {
        let paths = scan_absolute_paths(&code_only(
            "quote! { ::dreamvm_error::BifVisibility::Public }",
        ));
        let segments: Vec<Vec<String>> = paths.into_iter().map(|(_, s)| s).collect();

        assert!(
            segments.contains(&vec![
                "dreamvm_error".to_string(),
                "BifVisibility".to_string(),
                "Public".to_string(),
            ]),
            "got {segments:?}"
        );
    }

    /// Comments and string literals name paths no expansion emits.
    #[test]
    fn comments_and_strings_emit_nothing() {
        let code = code_only(
            r##"
            // ::dreamvm_error::FromALineComment
            /* ::dreamvm_error::FromABlockComment */
            /** ::dreamvm_error::FromADocComment */
            let message = "::dreamvm_error::FromAString";
            let raw = r#"::dreamvm_error::FromARawString"#;
            let real = ::dreamvm_error::Exception;
            "##,
        );

        assert!(code.contains("Exception"), "real code survives: {code}");
        for ghost in [
            "FromALineComment",
            "FromABlockComment",
            "FromADocComment",
            "FromAString",
            "FromARawString",
        ] {
            assert!(!code.contains(ghost), "{ghost} should be blanked: {code}");
        }
    }

    /// Blanking preserves offsets, so reported line numbers stay honest.
    #[test]
    fn blanking_preserves_line_numbers() {
        let source = "// ::dreamvm_error::Ghost\n\n::dreamvm_error::Exception\n";
        let paths = scan_absolute_paths(&code_only(source));

        assert_eq!(paths.len(), 1, "got {paths:?}");
        assert_eq!(paths[0].0, 3, "the surviving path is on line 3");
    }

    /// The macro's own rewrite test names `::dreamvm_bif_erlang::BIF_REGISTRY`,
    /// which no expansion emits. A test module is not the ABI.
    #[test]
    fn cfg_test_modules_emit_nothing() {
        let code = code_only(
            r#"
            fn real() { ::dreamvm_error::Exception }
            #[cfg(test)]
            mod tests {
                fn t() {
                    let nested = || { ::dreamvm_bif_erlang::BIF_REGISTRY };
                }
            }
            fn also_real() { ::dreamvm_term::Term }
            "#,
        );

        assert!(
            !code.contains("BIF_REGISTRY"),
            "test module blanked: {code}"
        );
        assert!(code.contains("Exception"), "code above survives: {code}");
        assert!(code.contains("Term"), "code below survives: {code}");
    }

    /// `#[cfg(test)]` on a non-module item has no body to blank, and must not
    /// swallow the code that follows it.
    #[test]
    fn cfg_test_on_a_non_module_item_blanks_nothing() {
        let code = code_only(
            r#"
            #[cfg(test)]
            use std::collections::BTreeMap;
            fn real() { ::dreamvm_error::Exception }
            "#,
        );

        assert!(code.contains("Exception"), "got {code}");
    }

    /// A keyword before the leading `::` still leaves the path absolute.
    ///
    /// Regression: treating any preceding identifier byte as a path segment
    /// silently dropped every `&mut dyn ::rustler::__private::...` parameter
    /// in `dreamvm-rustler-macros`, which is most of what that crate emits --
    /// 24 of its paths, including the `resources` alias entirely. The
    /// separator is the space, not the token class.
    #[test]
    fn a_keyword_before_the_leading_colons_still_starts_a_path() {
        let paths = scan_absolute_paths(&code_only(
            "timeslice: &mut dyn ::rustler::__private::resources::NativeLoadTimeslice,",
        ));
        let segments: Vec<Vec<String>> = paths.into_iter().map(|(_, s)| s).collect();

        assert!(
            segments.contains(&vec![
                "rustler".to_string(),
                "__private".to_string(),
                "resources".to_string(),
                "NativeLoadTimeslice".to_string(),
            ]),
            "got {segments:?}"
        );
    }

    /// Only an absolute path resolves in a consumer crate.
    #[test]
    fn a_relative_path_is_not_a_generated_path() {
        let paths = scan_absolute_paths(&code_only("let x = self::dreamvm_error::Exception;"));
        let heads: Vec<String> = paths
            .iter()
            .filter_map(|(_, s)| s.first().cloned())
            .collect();

        assert!(
            !heads.contains(&"dreamvm_error".to_string()),
            "got {heads:?}"
        );
    }

    /// A `macro_rules!` body reaches `__private` through `$crate`.
    #[test]
    fn dollar_crate_paths_are_generated_paths() {
        let paths = scan_absolute_paths(&code_only("$crate::__private::atom_from_name(name)"));
        let segments: Vec<Vec<String>> = paths.into_iter().map(|(_, s)| s).collect();

        assert!(
            segments.contains(&vec![
                "$crate".to_string(),
                "__private".to_string(),
                "atom_from_name".to_string(),
            ]),
            "got {segments:?}"
        );
    }

    // -----------------------------------------------------------------------
    // The alias table is read, not duplicated
    // -----------------------------------------------------------------------

    /// `facade_alias` is the macro's own crate-to-alias map.
    #[test]
    fn facade_alias_map_is_parsed_from_the_macro() {
        let map = facade_alias_map(
            r#"
            fn facade_alias(crate_name: &str) -> Option<&'static str> {
                match crate_name {
                    "dreamvm_error" => Some("error"),
                    "erly_symbols" => Some("symbols"),
                    _ => None,
                }
            }
            "#,
        )
        .expect("the match parses");

        assert_eq!(map.get("dreamvm_error").map(String::as_str), Some("error"));
        assert_eq!(map.get("erly_symbols").map(String::as_str), Some("symbols"));
        assert_eq!(map.len(), 2, "the wildcard arm is not a row");
    }

    /// A moved table must fail loudly rather than silently scan nothing.
    #[test]
    fn a_missing_facade_alias_table_is_an_error() {
        assert!(facade_alias_map("fn unrelated() {}").is_err());
    }

    // -----------------------------------------------------------------------
    // Exclusions expire
    // -----------------------------------------------------------------------

    /// Every exclusion's pin holds against the real lowering today.
    #[test]
    fn every_exclusion_pin_holds_against_the_committed_lowering() {
        let root = workspace_root().expect("workspace root");
        let lowering = read(&root.join(RUSTLER_MACROS).join("lib.rs")).expect("lowering source");
        let mut errors = Vec::new();

        check_exclusion_pins(&lowering, &mut errors);

        assert!(errors.is_empty(), "{errors:#?}");
    }

    /// A pin that moved withdraws its exclusion instead of quietly widening
    /// what the check ignores.
    #[test]
    fn a_moved_pin_expires_its_exclusion() {
        let mut errors = Vec::new();

        check_exclusion_pins("a lowering that pins nothing at all", &mut errors);

        // Four `present` pins fire; the `wants_process` row is an `absent` pin
        // and is satisfied by this source.
        assert_eq!(errors.len(), 4, "{errors:#?}");
        assert!(
            errors.iter().any(|e| e.contains("BifCostFn")),
            "{errors:#?}"
        );
        assert!(
            errors.iter().all(|e| !e.contains("ProcessBifRegistration")),
            "{errors:#?}"
        );
    }

    /// The `wants_process` exclusion expires the moment the lowering requests
    /// the process.
    #[test]
    fn an_absent_pin_expires_when_the_lowering_starts_using_it() {
        let mut errors = Vec::new();

        check_exclusion_pins("quote! { wants_process = true }", &mut errors);

        assert!(
            errors.iter().any(|e| e.contains("ProcessBifRegistration")),
            "{errors:#?}"
        );
    }

    // -----------------------------------------------------------------------
    // The real workspace
    // -----------------------------------------------------------------------

    /// The committed shim satisfies every path the committed macros emit.
    #[test]
    fn the_committed_workspace_is_consistent() {
        cmd_check_facade_aliases().expect("shim exports everything the macros emit");
    }
}
