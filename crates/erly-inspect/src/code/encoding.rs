//! Typed RPC envelope construction for `code:all_loaded/0`, `code:which/1`,
//! `code:module_status/0`, `code:module_status/1` (single and list forms),
//! `code:get_path/0`, `code:get_mode/0`, `code:where_is_file/1`,
//! `code:is_loaded/1`, `code:purge/1`, `code:soft_purge/1`, the code-path
//! family (`add_path/1,2`, `add_patha/1,2`, `add_pathz/1,2`,
//! `add_paths/1,2`, `add_pathsa/1,2`, `add_pathsz/1,2`, `del_path/1`,
//! `del_paths/1`, `set_path/1,2`, `replace_path/2,3`, `clear_cache/0`),
//! and the code-loading family (`load_file/1`, `load_abs/1,2`,
//! `load_binary/3`, `ensure_loaded/1`, `ensure_modules_loaded/1`,
//! `delete/1`) RPC envelopes.
//!
//! Read-only / status entry points:
//! - [`encode_all_loaded_call`]: `code:all_loaded()` -- list all loaded
//!   modules with their source paths.
//! - [`encode_which_call`]: `code:which(Module)` -- find where a module's
//!   object code lives.
//! - [`encode_module_status_call`]: `code:module_status(Module)` -- check
//!   whether a loaded module matches the BEAM file the code path yields.
//! - [`encode_module_status_list_call`]: `code:module_status(Modules)` --
//!   check the status of a list of modules in one call.
//! - [`encode_module_status_all_call`]: `code:module_status()` -- status
//!   of every loaded module in one call.
//! - [`encode_get_path_call`]: `code:get_path()` -- the current code path.
//! - [`encode_get_mode_call`]: `code:get_mode()` -- interactive or embedded.
//! - [`encode_where_is_file_call`]: `code:where_is_file(Filename)` -- find
//!   an arbitrary file on the code path.
//! - [`encode_is_loaded_call`]: `code:is_loaded(Module)` -- inspect only
//!   the loaded-module table.
//!
//! Mutating entry points:
//! - [`encode_purge_call`]: `code:purge(Module)` -- remove old code for
//!   a module. Destructive; kills processes still in old code.
//! - [`encode_soft_purge_call`]: `code:soft_purge(Module)` -- remove old
//!   code only if no processes are still using it. Destructive but safe;
//!   returns `BlockedByProcess` rather than killing processes.
//! - [`encode_add_path_call`], [`encode_add_patha_call`],
//!   [`encode_add_pathz_call`]: add a directory to the code path.
//! - [`encode_add_paths_call`], [`encode_add_pathsa_call`],
//!   [`encode_add_pathsz_call`]: add several directories. `add_pathsa`
//!   reverses input order at the front; the other forms add at the end.
//! - [`encode_del_path_call`], [`encode_del_paths_call`]: remove one or
//!   several directories or application names from the code path.
//! - [`encode_set_path_call`]: replace the whole code path.
//! - [`encode_replace_path_call`], [`encode_replace_path_cache_call`]:
//!   replace one code-path entry by application name.
//! - [`encode_load_file_call`], [`encode_load_abs_call`],
//!   [`encode_load_abs2_call`], [`encode_load_binary_call`]: load object
//!   code for a module.
//! - [`encode_ensure_loaded_call`]: load a module only if not already
//!   loaded.
//! - [`encode_ensure_modules_loaded_call`]: load a list of modules,
//!   collecting per-module failures rather than stopping at the first.
//! - [`encode_delete_call`]: mark the current version of a module as old.
//! - [`encode_clear_cache_call`]: clear every code-path directory cache.
//!
//! All entry points return an [`RpcEnvelope`] ready to feed to `Rpc::call`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::code::types::{AtomicLoadItem, DocSource, PathCache, PathNameOrDir};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `code:all_loaded()` envelope.
///
/// Returns a list of `{Module, Loaded}` tuples for all currently loaded
/// modules. `Loaded` is the module's recorded origin: a path string, the
/// atom `preloaded` or `cover_compiled`, or another atom label accepted
/// by `load_binary/3`.
///
/// Reference: `lib/kernel/src/code.erl:794-797`.
pub fn encode_all_loaded_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("all_loaded"),
        args: Term::Nil,
        label: "code:all_loaded",
    }
}

/// Encode a `code:which(Module)` envelope.
///
/// Returns the location of the object code for `Module`. OTP returns:
/// - A path string when the module is loaded from a file (recorded
///   verbatim from the loading call, so it need not be absolute).
/// - The atom `preloaded` for preloaded modules.
/// - The atom `cover_compiled` for Cover-compiled modules.
/// - Any other atom label recorded by `load_binary/3`.
/// - The atom `non_existing` when the module is not loaded and cannot be
///   found on the code path. The decoder surfaces this as `Ok(None)`.
///
/// Reference: `lib/kernel/src/code.erl:1779-1789`.
pub fn encode_which_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("which"),
        args: list1(Term::Atom(module.clone())),
        label: "code:which",
    }
}

/// Encode a `code:module_status(Module)` envelope.
///
/// Returns one of `not_loaded`, `loaded`, `modified`, or `removed`.
/// The decoder maps these to `ModuleStatus` variants.
///
/// Reference: `lib/kernel/src/code.erl:2083-2089`.
pub fn encode_module_status_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("module_status"),
        args: list1(Term::Atom(module.clone())),
        label: "code:module_status",
    }
}

/// Encode a `code:module_status(Modules)` (list form) envelope.
///
/// `Modules` is a list of module atoms. OTP's `module_status/1` list clause
/// dispatches on `is_list(Modules)` and returns `[{module(), module_status()}]`
/// -- one entry per module in the same order as the input list.
///
/// This is the same function name and arity as the single-module form
/// (`module_status(Module :: module())`); OTP distinguishes the two clauses
/// by guard: `is_list(Modules)` vs `is_atom(Module)`. Both are arity-1 on
/// the wire; use [`encode_module_status_call`] for the single-atom form.
///
/// The iterator yields owned atoms so they can move into the ETF list without
/// incrementing atom reference counts.
///
/// Reference: `lib/kernel/src/code.erl:2085-2087`.
pub fn encode_module_status_list_call(modules: impl IntoIterator<Item = Atom>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("module_status"),
        args: list1(atom_list(modules)),
        label: "code:module_status/1[list]",
    }
}

/// Encode a `code:module_status()` (no-arg form) envelope.
///
/// Returns `[{Module, ModuleStatus}]` -- the status of every currently
/// loaded module. The `ModuleStatus` atoms are the same set that
/// `module_status/1` uses: `not_loaded`, `loaded`, `modified`, `removed`.
///
/// Reference: `lib/kernel/src/code.erl:2054-2057`.
pub fn encode_module_status_all_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("module_status"),
        args: Term::Nil,
        label: "code:module_status/0",
    }
}

/// Encode a `code:get_path()` envelope.
///
/// Returns the current code path as a list of directory strings
/// (`[file:filename()]`). Each entry is a charlist (list of codepoint
/// integers) over dist.
///
/// Reference: `lib/kernel/src/code.erl:1063-1065`.
pub fn encode_get_path_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_path"),
        args: Term::Nil,
        label: "code:get_path",
    }
}

/// Encode a `code:get_mode()` envelope.
///
/// Returns `interactive` or `embedded`. The decoder maps these to
/// `CodeMode` variants.
///
/// Reference: `lib/kernel/src/code.erl:1278-1279`.
pub fn encode_get_mode_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_mode"),
        args: Term::Nil,
        label: "code:get_mode",
    }
}

/// Encode `code:where_is_file(Filename)`.
///
/// `filename` is encoded as a charlist. OTP searches the code path and
/// returns the matching directory entry joined with the filename, or
/// `non_existing`. The joined path is only as absolute as the code-path
/// entry it was found under.
pub fn encode_where_is_file_call(filename: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("where_is_file"),
        args: list1(str_to_charlist(filename)),
        label: "code:where_is_file/1",
    }
}

/// Encode `code:is_loaded(Module)`.
///
/// This only inspects the loaded-module table. It does not search the code
/// path as `code:which/1` does.
pub fn encode_is_loaded_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("is_loaded"),
        args: list1(Term::Atom(module.clone())),
        label: "code:is_loaded/1",
    }
}

/// Encode `code:clear_cache()`.
///
/// **Destructive.** Clears every directory cache maintained by the code
/// server.
pub fn encode_clear_cache_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("clear_cache"),
        args: Term::Nil,
        label: "code:clear_cache/0",
    }
}

/// Encode a `code:purge(Module)` envelope.
///
/// **Destructive.** Removes old code for `Module`. Any process lingering
/// in old code is killed (since OTP 20, lingering means holding a direct
/// reference to the old code). Returns `true` if any process needed to
/// be killed during the purge; `false` otherwise.
///
/// The decoder surfaces this as `PurgeResult { did_kill: bool }`; both
/// `true` and `false` are success -- the caller is told whether processes
/// lingering in old code were terminated.
///
/// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
/// `lib/kernel/src/code_server.erl:1202-1204`.
pub fn encode_purge_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("purge"),
        args: list1(Term::Atom(module.clone())),
        label: "code:purge",
    }
}

/// Encode a `code:soft_purge(Module)` envelope.
///
/// **Destructive, but safe.** Removes old code for `Module` only if no
/// process lingers in it (holds a direct reference to the old code).
/// Returns `true` when the purge succeeded
/// (`SoftPurgeResult::Purged`), or `false` when at least one process is
/// still using the old version (`SoftPurgeResult::BlockedByProcess`).
///
/// `BlockedByProcess` is NOT an error; it is a semantically distinct
/// success state that the caller must handle explicitly (retry, wait,
/// alert, etc.). The decoder surfaces this as `SoftPurgeResult` precisely
/// to prevent accidental coercion.
///
/// Reference: `lib/kernel/src/code.erl:738-740`.
pub fn encode_soft_purge_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("soft_purge"),
        args: list1(Term::Atom(module.clone())),
        label: "code:soft_purge",
    }
}

// ---------------------------------------------------------------------------
// Code-path family
// ---------------------------------------------------------------------------

/// Encode a `code:add_path(Dir)` envelope.
///
/// Adds `Dir` last in the code path. `add_path/1` is OTP's alias for
/// `add_pathz(Dir, nocache)`.
///
/// Reference: `lib/kernel/src/code.erl:1071` (`add_path/1`, forwards to
/// `add_path/2` -> `add_pathz/2`).
pub fn encode_add_path_call(dir: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_path"),
        args: list1(str_to_charlist(dir)),
        label: "code:add_path",
    }
}

/// Encode a `code:add_patha(Dir)` envelope.
///
/// Adds `Dir` first in the code path. If `Dir` already exists, it is moved
/// from its old position.
///
/// Reference: `lib/kernel/src/code.erl:1106` (`add_patha/1`).
pub fn encode_add_patha_call(dir: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_patha"),
        args: list1(str_to_charlist(dir)),
        label: "code:add_patha",
    }
}

/// Encode a `code:add_pathz(Dir)` envelope.
///
/// Adds `Dir` last in the code path. If `Dir` already exists, it is not
/// added again.
///
/// Reference: `lib/kernel/src/code.erl:1082` (`add_pathz/1`).
pub fn encode_add_pathz_call(dir: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_pathz"),
        args: list1(str_to_charlist(dir)),
        label: "code:add_pathz",
    }
}

/// Encode a `code:add_path(Dir, Cache)` envelope.
///
/// Same as [`encode_add_path_call`] with an explicit cache flag. Reply
/// shape and decoder (`parse_add_path_reply`) are identical to the 1-arity
/// form. The label carries the arity so transport-level diagnostics can
/// tell the two `add_path` envelopes apart.
///
/// Reference: `lib/kernel/src/code.erl:1077` (`add_path/2`).
pub fn encode_add_path_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_path"),
        args: proper_list(vec![str_to_charlist(dir), cache_atom(cache)]),
        label: "code:add_path/2",
    }
}

/// Encode a `code:add_patha(Dir, Cache)` envelope.
///
/// Same as [`encode_add_patha_call`] with an explicit cache flag. Reply
/// shape and decoder (`parse_add_patha_reply`) are identical to the
/// 1-arity form. The label carries the arity so transport-level
/// diagnostics can tell the two `add_patha` envelopes apart.
///
/// Reference: `lib/kernel/src/code.erl:1123` (`add_patha/2`).
pub fn encode_add_patha_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_patha"),
        args: proper_list(vec![str_to_charlist(dir), cache_atom(cache)]),
        label: "code:add_patha/2",
    }
}

/// Encode a `code:add_pathz(Dir, Cache)` envelope.
///
/// Same as [`encode_add_pathz_call`] with an explicit cache flag. Reply
/// shape and decoder (`parse_add_pathz_reply`) are identical to the
/// 1-arity form. The label carries the arity so transport-level
/// diagnostics can tell the two `add_pathz` envelopes apart.
///
/// Reference: `lib/kernel/src/code.erl:1099` (`add_pathz/2`).
pub fn encode_add_pathz_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("add_pathz"),
        args: proper_list(vec![str_to_charlist(dir), cache_atom(cache)]),
        label: "code:add_pathz/2",
    }
}

/// Encode `code:add_paths(Dirs)`.
///
/// **Destructive.** Adds directories to the end with OTP's default
/// `nocache` policy. Invalid individual directories are skipped; OTP still
/// returns `ok`.
pub fn encode_add_paths_call(dirs: &[String]) -> RpcEnvelope {
    bulk_paths_call("add_paths", dirs, None)
}

/// Encode `code:add_paths(Dirs, Cache)`.
///
/// **Destructive.** Adds directories to the end with an explicit cache
/// policy.
pub fn encode_add_paths_cache_call(dirs: &[String], cache: PathCache) -> RpcEnvelope {
    bulk_paths_call("add_paths", dirs, Some(cache))
}

/// Encode `code:add_pathsa(Dirs)`.
///
/// **Destructive.** Adds directories to the beginning in reverse input
/// order with OTP's default cache policy.
pub fn encode_add_pathsa_call(dirs: &[String]) -> RpcEnvelope {
    bulk_paths_call("add_pathsa", dirs, None)
}

/// Encode `code:add_pathsa(Dirs, Cache)`.
///
/// **Destructive.** Adds directories to the beginning in reverse input
/// order with an explicit cache policy.
pub fn encode_add_pathsa_cache_call(dirs: &[String], cache: PathCache) -> RpcEnvelope {
    bulk_paths_call("add_pathsa", dirs, Some(cache))
}

/// Encode `code:add_pathsz(Dirs)`.
///
/// **Destructive.** Adds directories to the end with OTP's default cache
/// policy.
pub fn encode_add_pathsz_call(dirs: &[String]) -> RpcEnvelope {
    bulk_paths_call("add_pathsz", dirs, None)
}

/// Encode `code:add_pathsz(Dirs, Cache)`.
///
/// **Destructive.** Adds directories to the end with an explicit cache
/// policy.
pub fn encode_add_pathsz_cache_call(dirs: &[String], cache: PathCache) -> RpcEnvelope {
    bulk_paths_call("add_pathsz", dirs, Some(cache))
}

/// Encode a `code:del_path(NameOrDir)` envelope.
///
/// Deletes a directory from the code path, matched either by application
/// name atom (`.../Name[-Vsn]/ebin`) or by full directory path.
///
/// Takes ownership so an application-name atom can move directly into the
/// request envelope without cloning.
///
/// Reference: `lib/kernel/src/code.erl:1209` (`del_path/1`).
pub fn encode_del_path_call(name_or_dir: PathNameOrDir) -> RpcEnvelope {
    let arg = match name_or_dir {
        PathNameOrDir::Name(name) => Term::Atom(name),
        PathNameOrDir::Dir(dir) => str_to_charlist(&dir),
    };
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("del_path"),
        args: list1(arg),
        label: "code:del_path",
    }
}

/// Encode `code:del_paths(NamesOrDirs)`.
///
/// **Destructive.** Removes each application name or directory. Missing or
/// invalid entries are ignored and OTP returns `ok`.
pub fn encode_del_paths_call(names_or_dirs: &[PathNameOrDir]) -> RpcEnvelope {
    let items = names_or_dirs.iter().map(path_name_or_dir_term).collect();
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("del_paths"),
        args: list1(proper_list(items)),
        label: "code:del_paths/1",
    }
}

/// Encode a `code:set_path(PathList)` envelope.
///
/// **Destructive.** Replaces the entire code path with `paths`.
///
/// Reference: `lib/kernel/src/code.erl:1022` (`set_path/1`).
pub fn encode_set_path_call(paths: &[String]) -> RpcEnvelope {
    let path_list = string_list(paths);
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("set_path"),
        args: list1(path_list),
        label: "code:set_path",
    }
}

/// Encode a `code:set_path(PathList, Cache)` envelope.
///
/// Same as [`encode_set_path_call`] with an explicit cache flag. Reply
/// shape and decoder (`parse_set_path_reply`) are identical to the
/// 1-arity form.
///
/// **Destructive.** Replaces the entire code path with `paths`.
///
/// Reference: `lib/kernel/src/code.erl:1040` (`set_path/2`).
pub fn encode_set_path_cache_call(paths: &[String], cache: PathCache) -> RpcEnvelope {
    let path_list = string_list(paths);
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("set_path"),
        args: proper_list(vec![path_list, cache_atom(cache)]),
        label: "code:set_path/2",
    }
}

/// Encode a `code:replace_path(Name, Dir)` envelope.
///
/// Replaces the code-path entry named `Name` with `dir`; if `Name` does not
/// already exist, appends `dir` last in the path. Defaults to `nocache`
/// (OTP's `replace_path/2` forwards to `replace_path/3` with `nocache`).
///
/// Reference: `lib/kernel/src/code.erl:1234-1235` (`replace_path/2`).
pub fn encode_replace_path_call(name: &Atom, dir: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("replace_path"),
        args: proper_list(vec![Term::Atom(name.clone()), str_to_charlist(dir)]),
        label: "code:replace_path/2",
    }
}

/// Encode a `code:replace_path(Name, Dir, Cache)` envelope.
///
/// Same as [`encode_replace_path_call`] with an explicit cache flag.
///
/// Reference: `lib/kernel/src/code.erl:1264-1266` (`replace_path/3`).
pub fn encode_replace_path_cache_call(name: &Atom, dir: &str, cache: PathCache) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("replace_path"),
        args: proper_list(vec![
            Term::Atom(name.clone()),
            str_to_charlist(dir),
            cache_atom(cache),
        ]),
        label: "code:replace_path/3",
    }
}

// ---------------------------------------------------------------------------
// Code-loading family
// ---------------------------------------------------------------------------

/// Encode a `code:load_file(Module)` envelope.
///
/// Loads `Module` by searching the code path for its object code file.
///
/// Reference: `lib/kernel/src/code.erl:559` (`load_file/1`).
pub fn encode_load_file_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("load_file"),
        args: list1(Term::Atom(module.clone())),
        label: "code:load_file",
    }
}

/// Encode a `code:load_abs(Filename)` envelope.
///
/// Like `load_file/1`, except `Filename` is an absolute or relative
/// filename (no extension) and the code path is not searched. The target
/// module name is derived from `Filename`'s basename.
///
/// Reference: `lib/kernel/src/code.erl:627-628` (`load_abs/1`).
pub fn encode_load_abs_call(file: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("load_abs"),
        args: list1(str_to_charlist(file)),
        label: "code:load_abs/1",
    }
}

/// Encode a `code:load_abs(Filename, Module)` envelope.
///
/// Same as [`encode_load_abs_call`], but names the target module
/// explicitly rather than deriving it from `Filename`.
///
/// Reference: `lib/kernel/src/code.erl:633` (`load_abs/2`).
pub fn encode_load_abs2_call(file: &str, module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("load_abs"),
        args: proper_list(vec![str_to_charlist(file), Term::Atom(module.clone())]),
        label: "code:load_abs/2",
    }
}

/// Encode a `code:load_binary(Module, Filename, Binary)` envelope.
///
/// Loads object code for `Module` directly from `binary`. `filename` is a
/// record-keeping label only; the code server does not open or read it.
/// This is the load path that works even when the peer's code server is in
/// `embedded` mode.
///
/// Passing an owned [`Vec<u8>`] moves its allocation directly into the ETF
/// binary. Other byte containers may use their `Into<Vec<u8>>` conversion.
///
/// Reference: `lib/kernel/src/code.erl:667-668` (`load_binary/3`).
pub fn encode_load_binary_call(
    module: &Atom,
    filename: &str,
    binary: impl Into<Vec<u8>>,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("load_binary"),
        args: proper_list(vec![
            Term::Atom(module.clone()),
            str_to_charlist(filename),
            Term::Binary(binary.into()),
        ]),
        label: "code:load_binary",
    }
}

/// Encode a `code:ensure_loaded(Module)` envelope.
///
/// Loads `Module` like `load_file/1`, unless it is already loaded (an
/// already-loaded module returns `{module, Module}` in every code-server
/// mode). For a not-yet-loaded module, `embedded` mode returns
/// `{error, embedded}` instead of loading on demand.
///
/// Reference: `lib/kernel/src/code.erl:581` (`ensure_loaded/1`).
pub fn encode_ensure_loaded_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("ensure_loaded"),
        args: list1(Term::Atom(module.clone())),
        label: "code:ensure_loaded",
    }
}

/// Encode a `code:ensure_modules_loaded(Modules)` envelope.
///
/// Loads any module in `modules` not already loaded, like `load_file/1` --
/// even in `embedded` mode (unlike `ensure_loaded/1`). Collects per-module
/// failures rather than stopping at the first.
///
/// The iterator yields owned atoms so they can move into the ETF list without
/// incrementing atom reference counts.
///
/// Reference: `lib/kernel/src/code.erl:1319` (`ensure_modules_loaded/1`).
pub fn encode_ensure_modules_loaded_call(modules: impl IntoIterator<Item = Atom>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("ensure_modules_loaded"),
        args: list1(atom_list(modules)),
        label: "code:ensure_modules_loaded",
    }
}

/// Encode a `code:delete(Module)` envelope.
///
/// **Destructive.** Marks the current code for `Module` as old. Processes
/// already running the code may continue; no new calls into it are
/// possible until it is reloaded. Use `purge/1` or `soft_purge/1` to
/// retire an existing old version first if `delete/1` returns `false`.
///
/// Reference: `lib/kernel/src/code.erl:702` (`delete/1`).
pub fn encode_delete_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("delete"),
        args: list1(Term::Atom(module.clone())),
        label: "code:delete",
    }
}

/// Encode `code:get_object_code(Module)`.
pub fn encode_get_object_code_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_object_code"),
        args: list1(Term::Atom(module.clone())),
        label: "code:get_object_code",
    }
}

/// Encode `code:atomic_load(Modules)`.
///
/// **Destructive.** OTP prepares every item before making all modules
/// current atomically. A preparation failure leaves every module unchanged.
pub fn encode_atomic_load_call(items: &[AtomicLoadItem]) -> RpcEnvelope {
    let modules = proper_list(
        items
            .iter()
            .map(|item| match item {
                AtomicLoadItem::Module(module) => Term::Atom(module.clone()),
                AtomicLoadItem::Binary {
                    module,
                    filename,
                    binary,
                } => Term::Tuple(vec![
                    Term::Atom(module.clone()),
                    str_to_charlist(filename),
                    Term::Binary(binary.clone()),
                ]),
            })
            .collect(),
    );
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("atomic_load"),
        args: list1(modules),
        label: "code:atomic_load",
    }
}

/// Encode `code:get_doc(Module)` using OTP's default source order.
pub fn encode_get_doc_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_doc"),
        args: list1(Term::Atom(module.clone())),
        label: "code:get_doc/1",
    }
}

/// Encode `code:get_doc(Module, #{sources => Sources})`.
///
/// OTP tries the sources in slice order and falls through to the next
/// source only on `{error, missing}`; any other result is returned
/// immediately. An empty slice matches no source clause and returns
/// `{error, missing}` unconditionally, whether or not the module exists
/// (pinned OTP 29.1.2 `lib/kernel/src/code.erl` `get_doc/2`).
pub fn encode_get_doc_with_sources_call(module: &Atom, sources: &[DocSource]) -> RpcEnvelope {
    let sources = proper_list(
        sources
            .iter()
            .map(|source| {
                Term::Atom(Atom::known(match source {
                    DocSource::Eep48 => "eep48",
                    DocSource::DebugInfo => "debug_info",
                }))
            })
            .collect(),
    );
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_doc"),
        args: proper_list(vec![
            Term::Atom(module.clone()),
            Term::Map(vec![(Term::Atom(Atom::known("sources")), sources)]),
        ]),
        label: "code:get_doc/2",
    }
}

/// Encode `code:clash()`.
///
/// The peer writes its clash report to its RPC caller's group leader.
pub fn encode_clash_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("clash"),
        args: Term::Nil,
        label: "code:clash",
    }
}

/// Encode `code:modified_modules()`.
pub fn encode_modified_modules_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("modified_modules"),
        args: Term::Nil,
        label: "code:modified_modules",
    }
}

/// Encode `code:get_debug_info(Module)`.
pub fn encode_get_debug_info_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_debug_info"),
        args: list1(Term::Atom(module.clone())),
        label: "code:get_debug_info",
    }
}

/// Encode `code:module_md5(Beam)`.
pub fn encode_module_md5_call(beam: &[u8]) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("module_md5"),
        args: list1(Term::Binary(beam.to_vec())),
        label: "code:module_md5",
    }
}

/// Encode `code:get_chunk(Beam, Chunk)`.
///
/// `chunk` is the four-character BEAM chunk identifier, such as `AtU8`,
/// `Code`, or `Docs`. OTP reports invalid identifiers through `badrpc`.
pub fn encode_get_chunk_call(beam: &[u8], chunk: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("get_chunk"),
        args: proper_list(vec![Term::Binary(beam.to_vec()), str_to_charlist(chunk)]),
        label: "code:get_chunk",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn list1(elem: Term) -> Term {
    proper_list(vec![elem])
}

fn cache_atom(cache: PathCache) -> Term {
    match cache {
        PathCache::Cache => Term::Atom(Atom::known("cache")),
        PathCache::NoCache => Term::Atom(Atom::known("nocache")),
    }
}

fn bulk_paths_call(
    function: &'static str,
    dirs: &[String],
    cache: Option<PathCache>,
) -> RpcEnvelope {
    let paths = string_list(dirs);
    let args = match cache {
        Some(cache) => proper_list(vec![paths, cache_atom(cache)]),
        None => list1(paths),
    };
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known(function),
        args,
        label: match (function, cache) {
            ("add_paths", None) => "code:add_paths/1",
            ("add_paths", Some(_)) => "code:add_paths/2",
            ("add_pathsa", None) => "code:add_pathsa/1",
            ("add_pathsa", Some(_)) => "code:add_pathsa/2",
            ("add_pathsz", None) => "code:add_pathsz/1",
            ("add_pathsz", Some(_)) => "code:add_pathsz/2",
            _ => unreachable!("bulk_paths_call only accepts public bulk path functions"),
        },
    }
}

fn path_name_or_dir_term(value: &PathNameOrDir) -> Term {
    match value {
        PathNameOrDir::Name(name) => Term::Atom(name.clone()),
        PathNameOrDir::Dir(dir) => str_to_charlist(dir),
    }
}

fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn atom_list(atoms: impl IntoIterator<Item = Atom>) -> Term {
    proper_list(atoms.into_iter().map(Term::Atom).collect())
}

fn string_list(items: &[String]) -> Term {
    proper_list(items.iter().map(|s| str_to_charlist(s)).collect())
}

/// Encode a Rust `&str` as an Erlang charlist.
///
/// Each Unicode scalar is encoded as `Term::SmallInteger` when it fits a
/// byte (the shape both `erly-etf`'s STRING_EXT writer and `erly-dist`'s
/// cached list writer need for OTP's compact byte-list encoding) and as
/// `Term::Integer(codepoint as i32)` otherwise. Empty strings produce
/// `Term::Nil`. `code`'s path and filename arguments are `file:filename()`
/// over dist, the same charlist-only wire shape as `erly-file`'s requests.
fn str_to_charlist(s: &str) -> Term {
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    proper_list(elements)
}
