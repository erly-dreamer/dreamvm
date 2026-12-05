//! `CodeTokioClient` connection type and async `code` function wrappers.

use std::time::Duration;

use crate::code::{
    AddPathOutcome, AtomicLoadItem, AtomicLoadOutcome, CodeMode, DebugInfo, DelPathOutcome,
    DeleteResult, DocOutcome, DocSource, EnsureModulesLoadedOutcome, LoadOutcome, ModuleEntry,
    ModuleSource, ModuleStatus, ObjectCode, PathCache, PathNameOrDir, PurgeResult,
    ReplacePathOutcome, SetPathOutcome, SoftPurgeResult, encode_add_path_cache_call,
    encode_add_path_call, encode_add_patha_cache_call, encode_add_patha_call,
    encode_add_paths_cache_call, encode_add_paths_call, encode_add_pathsa_cache_call,
    encode_add_pathsa_call, encode_add_pathsz_cache_call, encode_add_pathsz_call,
    encode_add_pathz_cache_call, encode_add_pathz_call, encode_all_loaded_call,
    encode_atomic_load_call, encode_clash_call, encode_clear_cache_call, encode_del_path_call,
    encode_del_paths_call, encode_delete_call, encode_ensure_loaded_call,
    encode_ensure_modules_loaded_call, encode_get_chunk_call, encode_get_debug_info_call,
    encode_get_doc_call, encode_get_doc_with_sources_call, encode_get_mode_call,
    encode_get_object_code_call, encode_get_path_call, encode_is_loaded_call, encode_load_abs_call,
    encode_load_abs2_call, encode_load_binary_call, encode_load_file_call,
    encode_modified_modules_call, encode_module_md5_call, encode_module_status_all_call,
    encode_module_status_call, encode_purge_call, encode_replace_path_cache_call,
    encode_replace_path_call, encode_set_path_cache_call, encode_set_path_call,
    encode_soft_purge_call, encode_where_is_file_call, encode_which_call, parse_add_path_reply,
    parse_add_patha_reply, parse_add_pathz_reply, parse_all_loaded_reply, parse_atomic_load_reply,
    parse_bulk_path_reply, parse_clash_reply, parse_clear_cache_reply, parse_del_path_reply,
    parse_delete_reply, parse_ensure_loaded_reply, parse_ensure_modules_loaded_reply,
    parse_get_chunk_reply, parse_get_debug_info_reply, parse_get_doc_reply, parse_get_mode_reply,
    parse_get_object_code_reply, parse_get_path_reply, parse_is_loaded_reply, parse_load_abs_reply,
    parse_load_abs2_reply, parse_load_binary_reply, parse_load_file_reply,
    parse_modified_modules_reply, parse_module_md5_reply, parse_module_status_all_reply,
    parse_module_status_reply, parse_purge_reply, parse_replace_path_reply, parse_set_path_reply,
    parse_soft_purge_reply, parse_where_is_file_reply, parse_which_reply,
};
use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::{Atom, NodeName};

use crate::code::tokio::error::CodeTokioClientError;

/// An async connection to a remote BEAM node for querying and managing the
/// code server.
///
/// Wraps `code:all_loaded/0`, `code:which/1`, `code:module_status/1`,
/// `code:module_status_all/0`, `code:get_path/0`, `code:get_mode/0`,
/// `code:purge/1`, `code:soft_purge/1`, the code-path family
/// (`add_path/1`, `add_patha/1`, `add_pathz/1`, `del_path/1`,
/// `set_path/1`, `replace_path/2,3`), and the code-loading family
/// (`load_file/1`, `load_abs/1,2`, `load_binary/3`, `ensure_loaded/1`,
/// `ensure_modules_loaded/1`, `delete/1`) via the BEAM distribution
/// protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed code-server query and mutation surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`erly_dist::tokio::DistConnection`] adapter via
/// [`CodeTokioClient::connect`].
pub struct CodeTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, CodeTokioClientError>,
    PeerInfo,
);

impl CodeTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for code-server queries.
    ///
    /// Validates the local caller identity before network I/O, then performs
    /// the full EPMD lookup + dist handshake via
    /// [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CodeTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(CodeTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(CodeTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> CodeTokioClient<A> {
    /// Build a `CodeTokioClient` from caller-supplied parts.
    ///
    /// Constructor for wiring a non-default transport, or for accepting an
    /// already-authenticated `(adapter, rpc, peer_info)` triple produced
    /// elsewhere (for example by another facade that already ran the EPMD
    /// lookup + dist handshake). The parts are **moved into this client**:
    /// `AsyncClient::spawn` drives the adapter from its own task, so
    /// serving several same-codec clients from one connection requires a
    /// caller-supplied transport that supports sharing. Also the entry
    /// point tests use to drive the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CodeTokioClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The identity of the remote peer this client was constructed with.
    ///
    /// `connect` records the identity the completed dist handshake
    /// produced; [`Self::with_adapter`] stores the caller-supplied
    /// [`PeerInfo`] verbatim.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    // ----- all_loaded -----

    /// Query `code:all_loaded()`.
    ///
    /// Returns every module the peer currently has loaded, each with the
    /// recorded origin of its object code (`File(path)`, `Preloaded`, or
    /// `CoverCompiled`). This is the loaded-module table; path lookup is
    /// a separate question answered by [`which`](Self::which).
    ///
    /// Reference: `lib/kernel/src/code.erl:794-797`.
    pub async fn all_loaded(&self) -> Result<Vec<ModuleEntry>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_all_loaded_call()).await?;
        parse_all_loaded_reply(reply).map_err(Into::into)
    }

    // ----- which -----

    /// Query `code:which(Module)`.
    ///
    /// Returns the source location of the given module's object code:
    /// - `Ok(Some(ModuleSource::File(path)))` for a file-loaded module.
    /// - `Ok(Some(ModuleSource::Preloaded))` for a preloaded module.
    /// - `Ok(Some(ModuleSource::CoverCompiled))` for a Cover-compiled module.
    /// - `Ok(None)` when the module is not loaded and cannot be found on
    ///   the code path (OTP returned `non_existing`).
    ///
    /// Reference: `lib/kernel/src/code.erl:1779-1789`.
    pub async fn which(&self, module: &Atom) -> Result<Option<ModuleSource>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_which_call(module)).await?;
        parse_which_reply(reply).map_err(Into::into)
    }

    /// Search the code path for an arbitrary filename.
    ///
    /// Returns the peer's effective code-path entry joined with the
    /// filename (`filename:append/2` in the code server's
    /// `where_is_file/3`), or `None` when OTP returns `non_existing`. The
    /// result carries the entry the peer actually searches, which need not
    /// match the list given to `set_path`: OTP normalizes list entries and
    /// can substitute archive paths (`lib/kernel/src/code.erl:1040-1055`),
    /// and an entry may be relative, so the joined path is only as
    /// absolute as that entry.
    ///
    /// Reference: `lib/kernel/src/code.erl` `where_is_file/1`;
    /// `lib/kernel/src/code_server.erl` `where_is_file/3`.
    pub async fn where_is_file(
        &self,
        filename: &str,
    ) -> Result<Option<String>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_where_is_file_call(filename)).await?;
        parse_where_is_file_reply(reply).map_err(Into::into)
    }

    /// Return the source of a loaded module, or `None` when not loaded.
    ///
    /// This only checks the loaded-module table. Use [`which`](Self::which)
    /// when the code path should also be searched.
    ///
    /// Reference: `lib/kernel/src/code.erl` `is_loaded/1`.
    pub async fn is_loaded(
        &self,
        module: &Atom,
    ) -> Result<Option<ModuleSource>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_is_loaded_call(module)).await?;
        parse_is_loaded_reply(reply).map_err(Into::into)
    }

    /// Clear every code-path directory cache.
    ///
    /// **Destructive.** Returns `Ok(())` only for OTP's literal `ok`
    /// reply.
    pub async fn clear_cache(&self) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_clear_cache_call()).await?;
        parse_clear_cache_reply(reply).map_err(Into::into)
    }

    // ----- module_status -----

    /// Query `code:module_status(Module)`.
    ///
    /// Returns one of `NotLoaded`, `Loaded`, `Modified`, or `Removed`.
    ///
    /// Reference: `lib/kernel/src/code.erl:2083-2089`.
    pub async fn module_status(&self, module: &Atom) -> Result<ModuleStatus, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_module_status_call(module)).await?;
        parse_module_status_reply(reply).map_err(Into::into)
    }

    // ----- purge -----

    /// Query `code:purge(Module)`.
    ///
    /// **DESTRUCTIVE.** Removes old (replaced) code for `Module`. Any
    /// process lingering in old code is killed by the VM; since OTP 20 a
    /// process lingers when it holds a direct reference to the old code,
    /// which includes but is not limited to still executing it. Use
    /// `soft_purge` if you want to avoid killing processes.
    ///
    /// Returns `PurgeResult { did_kill: true }` when at least one process
    /// lingering in old code was killed during the purge;
    /// `PurgeResult { did_kill: false }` when no processes needed to be
    /// killed. Both are success.
    ///
    /// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
    /// `lib/kernel/src/code_server.erl:1202-1204`.
    pub async fn purge(&self, module: &Atom) -> Result<PurgeResult, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_purge_call(module)).await?;
        parse_purge_reply(reply).map_err(Into::into)
    }

    // ----- soft_purge -----

    /// Query `code:soft_purge(Module)`.
    ///
    /// Removes old code for `Module` only when no process lingers in it
    /// (holds a direct reference to the old code). Unlike `purge`, this
    /// never kills processes.
    ///
    /// Returns:
    /// - `Ok(SoftPurgeResult::Purged)`: the purge was not blocked (old code
    ///   was removed, or no old code existed).
    /// - `Ok(SoftPurgeResult::BlockedByProcess)`: not an error; the purge
    ///   was skipped because at least one process is still using the old
    ///   version.
    ///
    /// Reference: `lib/kernel/src/code.erl:724-740`.
    pub async fn soft_purge(&self, module: &Atom) -> Result<SoftPurgeResult, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_soft_purge_call(module)).await?;
        parse_soft_purge_reply(reply).map_err(Into::into)
    }

    // ----- module_status_all -----

    /// Query `code:module_status/0`, the bulk form.
    ///
    /// Returns the status (`NotLoaded | Loaded | Modified | Removed`) for
    /// each module the peer currently has loaded (the code server samples
    /// its `all_loaded/0` set), in one RPC. `NotLoaded` appears only when a
    /// module is unloaded concurrently between that snapshot and its status
    /// check. The list is non-empty in practice (preloaded modules alone
    /// produce dozens of entries). Order is unspecified.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:module_status/0` (bulk form).
    pub async fn module_status_all(
        &self,
    ) -> Result<Vec<(Atom, ModuleStatus)>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_module_status_all_call()).await?;
        parse_module_status_all_reply(reply).map_err(Into::into)
    }

    // ----- get_path -----

    /// Query `code:get_path/0`.
    ///
    /// Returns the code server's current load path, an ordered list of
    /// filesystem directories searched for `.beam` files. The list can be
    /// empty (the code server accepts `set_path([])`, and the wire carries
    /// an empty list); a freshly booted node has at least the `kernel` and
    /// `stdlib` directories.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:get_path/0`.
    pub async fn get_path(&self) -> Result<Vec<String>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_path_call()).await?;
        parse_get_path_reply(reply).map_err(Into::into)
    }

    // ----- get_mode -----

    /// Query `code:get_mode/0`.
    ///
    /// Returns `CodeMode::Interactive` or `CodeMode::Embedded`. The mode is
    /// fixed at boot via the `-mode` argument; this call is informational
    /// and never mutates code-server state.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:get_mode/0`.
    pub async fn get_mode(&self) -> Result<CodeMode, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_mode_call()).await?;
        parse_get_mode_reply(reply).map_err(Into::into)
    }

    // ----- add_path / add_patha / add_pathz -----

    /// Call `code:add_path(Dir)`.
    ///
    /// **Destructive.** Adds `dir` last in the code path.
    ///
    /// Reference: `lib/kernel/src/code.erl:1071`.
    pub async fn add_path(&self, dir: &str) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_path_call(dir)).await?;
        parse_add_path_reply(reply).map_err(Into::into)
    }

    /// Call `code:add_patha(Dir)`.
    ///
    /// **Destructive.** Adds `dir` first in the code path, moving it from
    /// its old position if already present.
    ///
    /// Reference: `lib/kernel/src/code.erl:1106`.
    pub async fn add_patha(&self, dir: &str) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_patha_call(dir)).await?;
        parse_add_patha_reply(reply).map_err(Into::into)
    }

    /// Call `code:add_pathz(Dir)`.
    ///
    /// **Destructive.** Adds `dir` last in the code path.
    ///
    /// Reference: `lib/kernel/src/code.erl:1082`.
    pub async fn add_pathz(&self, dir: &str) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_pathz_call(dir)).await?;
        parse_add_pathz_reply(reply).map_err(Into::into)
    }

    /// Call `code:add_path(Dir, Cache)`.
    ///
    /// Same as [`add_path`](Self::add_path) with an explicit cache flag.
    ///
    /// Reference: `lib/kernel/src/code.erl:1077`.
    pub async fn add_path_cache(
        &self,
        dir: &str,
        cache: PathCache,
    ) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_path_cache_call(dir, cache))
            .await?;
        parse_add_path_reply(reply).map_err(Into::into)
    }

    /// Call `code:add_patha(Dir, Cache)`.
    ///
    /// Same as [`add_patha`](Self::add_patha) with an explicit cache flag.
    ///
    /// Reference: `lib/kernel/src/code.erl:1123`.
    pub async fn add_patha_cache(
        &self,
        dir: &str,
        cache: PathCache,
    ) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_patha_cache_call(dir, cache))
            .await?;
        parse_add_patha_reply(reply).map_err(Into::into)
    }

    /// Call `code:add_pathz(Dir, Cache)`.
    ///
    /// Same as [`add_pathz`](Self::add_pathz) with an explicit cache flag.
    ///
    /// Reference: `lib/kernel/src/code.erl:1099`.
    pub async fn add_pathz_cache(
        &self,
        dir: &str,
        cache: PathCache,
    ) -> Result<AddPathOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_pathz_cache_call(dir, cache))
            .await?;
        parse_add_pathz_reply(reply).map_err(Into::into)
    }

    /// Add directories to the end of the code path.
    ///
    /// **Destructive.** Uses OTP's default `nocache` policy. Invalid
    /// individual directories are skipped and the bulk operation still
    /// returns `Ok(())`.
    pub async fn add_paths(&self, dirs: &[String]) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_paths_call(dirs)).await?;
        parse_bulk_path_reply(reply, "code:add_paths/1").map_err(Into::into)
    }

    /// Add directories to the end with an explicit cache policy.
    ///
    /// **Destructive.** `PathCache::Cache` enables directory caching;
    /// `PathCache::NoCache` disables it.
    pub async fn add_paths_cache(
        &self,
        dirs: &[String],
        cache: PathCache,
    ) -> Result<(), CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_paths_cache_call(dirs, cache))
            .await?;
        parse_bulk_path_reply(reply, "code:add_paths/2").map_err(Into::into)
    }

    /// Add directories to the beginning, reversing their input order.
    ///
    /// **Destructive.** Uses OTP's default cache policy.
    pub async fn add_pathsa(&self, dirs: &[String]) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_pathsa_call(dirs)).await?;
        parse_bulk_path_reply(reply, "code:add_pathsa/1").map_err(Into::into)
    }

    /// Add directories to the beginning with an explicit cache policy.
    ///
    /// **Destructive.** OTP inserts the input in reverse order.
    pub async fn add_pathsa_cache(
        &self,
        dirs: &[String],
        cache: PathCache,
    ) -> Result<(), CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_pathsa_cache_call(dirs, cache))
            .await?;
        parse_bulk_path_reply(reply, "code:add_pathsa/2").map_err(Into::into)
    }

    /// Add directories to the end of the code path.
    ///
    /// **Destructive.** Uses OTP's default cache policy.
    pub async fn add_pathsz(&self, dirs: &[String]) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_add_pathsz_call(dirs)).await?;
        parse_bulk_path_reply(reply, "code:add_pathsz/1").map_err(Into::into)
    }

    /// Add directories to the end with an explicit cache policy.
    ///
    /// **Destructive.**
    pub async fn add_pathsz_cache(
        &self,
        dirs: &[String],
        cache: PathCache,
    ) -> Result<(), CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_add_pathsz_cache_call(dirs, cache))
            .await?;
        parse_bulk_path_reply(reply, "code:add_pathsz/2").map_err(Into::into)
    }

    // ----- del_path -----

    /// Call `code:del_path(NameOrDir)`.
    ///
    /// **Destructive.** Removes a directory from the code path, matched
    /// either by application name atom or by full directory path.
    ///
    /// Takes ownership so an application-name atom can move directly into
    /// the request without cloning; a directory string is encoded as a
    /// charlist. Clone the value explicitly when it must be reused.
    ///
    /// Reference: `lib/kernel/src/code.erl:1209`.
    pub async fn del_path(
        &self,
        name_or_dir: PathNameOrDir,
    ) -> Result<DelPathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_del_path_call(name_or_dir)).await?;
        parse_del_path_reply(reply).map_err(Into::into)
    }

    /// Delete multiple application names or directories from the code path.
    ///
    /// **Destructive.** Missing or invalid entries are ignored and OTP
    /// returns `ok`.
    pub async fn del_paths(&self, values: &[PathNameOrDir]) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_del_paths_call(values)).await?;
        parse_bulk_path_reply(reply, "code:del_paths/1").map_err(Into::into)
    }

    // ----- set_path -----

    /// Call `code:set_path(PathList)`.
    ///
    /// **Destructive.** Replaces the entire code path with `paths`.
    ///
    /// Reference: `lib/kernel/src/code.erl:1022`.
    pub async fn set_path(&self, paths: &[String]) -> Result<SetPathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_set_path_call(paths)).await?;
        parse_set_path_reply(reply).map_err(Into::into)
    }

    /// Call `code:set_path(PathList, Cache)`.
    ///
    /// Same as [`set_path`](Self::set_path) with an explicit cache flag.
    ///
    /// Reference: `lib/kernel/src/code.erl:1040`.
    pub async fn set_path_cache(
        &self,
        paths: &[String],
        cache: PathCache,
    ) -> Result<SetPathOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_path_cache_call(paths, cache))
            .await?;
        parse_set_path_reply(reply).map_err(Into::into)
    }

    // ----- replace_path -----

    /// Call `code:replace_path(Name, Dir)`.
    ///
    /// **Destructive.** Replaces the code-path entry named `name` with
    /// `dir` (or appends `dir` if `name` is not found). Defaults to
    /// `nocache`.
    ///
    /// Reference: `lib/kernel/src/code.erl:1234-1235`.
    pub async fn replace_path(
        &self,
        name: &Atom,
        dir: &str,
    ) -> Result<ReplacePathOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_replace_path_call(name, dir)).await?;
        parse_replace_path_reply(reply).map_err(Into::into)
    }

    /// Call `code:replace_path(Name, Dir, Cache)`.
    ///
    /// Same as [`replace_path`](Self::replace_path) with an explicit cache
    /// flag.
    ///
    /// Reference: `lib/kernel/src/code.erl:1264-1266`.
    pub async fn replace_path_cache(
        &self,
        name: &Atom,
        dir: &str,
        cache: PathCache,
    ) -> Result<ReplacePathOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_replace_path_cache_call(name, dir, cache))
            .await?;
        parse_replace_path_reply(reply).map_err(Into::into)
    }

    // ----- load_file -----

    /// Call `code:load_file(Module)`.
    ///
    /// **Destructive.** Loads `module` by searching the code path for its
    /// object code file.
    ///
    /// Reference: `lib/kernel/src/code.erl:559`.
    pub async fn load_file(&self, module: &Atom) -> Result<LoadOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_load_file_call(module)).await?;
        parse_load_file_reply(reply).map_err(Into::into)
    }

    // ----- load_abs -----

    /// Call `code:load_abs(Filename)`.
    ///
    /// **Destructive.** Loads object code directly from `file` (no
    /// extension, no code-path search); the target module name is derived
    /// from `file`'s basename.
    ///
    /// Reference: `lib/kernel/src/code.erl:627-628`.
    pub async fn load_abs(&self, file: &str) -> Result<LoadOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_load_abs_call(file)).await?;
        parse_load_abs_reply(reply).map_err(Into::into)
    }

    /// Call `code:load_abs(Filename, Module)`.
    ///
    /// Same as [`load_abs`](Self::load_abs), but names the target module
    /// explicitly.
    ///
    /// Reference: `lib/kernel/src/code.erl:633`.
    pub async fn load_abs2(
        &self,
        file: &str,
        module: &Atom,
    ) -> Result<LoadOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_load_abs2_call(file, module)).await?;
        parse_load_abs2_reply(reply).map_err(Into::into)
    }

    // ----- load_binary -----

    /// Call `code:load_binary(Module, Filename, Binary)`.
    ///
    /// **Destructive.** Loads object code for `module` directly from
    /// `binary`. Works even when the peer's code server is in `embedded`
    /// mode. `filename` is a record-keeping label only. Passing an owned
    /// `Vec<u8>` moves its allocation directly into the request.
    ///
    /// Reference: `lib/kernel/src/code.erl:667-668`.
    pub async fn load_binary<B>(
        &self,
        module: &Atom,
        filename: &str,
        binary: B,
    ) -> Result<LoadOutcome, CodeTokioClientError>
    where
        B: Into<Vec<u8>>,
    {
        let reply = self
            .0
            .run_rpc(encode_load_binary_call(module, filename, binary))
            .await?;
        parse_load_binary_reply(reply).map_err(Into::into)
    }

    // ----- ensure_loaded -----

    /// Call `code:ensure_loaded(Module)`.
    ///
    /// **Destructive (conditionally).** Loads `module` like `load_file/1`
    /// unless it is already loaded; an already-loaded module returns
    /// `{module, Module}` in every code-server mode. `{error, embedded}` is
    /// returned only for a not-yet-loaded module on a peer in `embedded`
    /// mode.
    ///
    /// Reference: `lib/kernel/src/code.erl:581`.
    pub async fn ensure_loaded(&self, module: &Atom) -> Result<LoadOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_ensure_loaded_call(module)).await?;
        parse_ensure_loaded_reply(reply).map_err(Into::into)
    }

    // ----- ensure_modules_loaded -----

    /// Call `code:ensure_modules_loaded(Modules)`.
    ///
    /// **Destructive (conditionally).** Loads any module in `modules` not
    /// already loaded, even on a peer in `embedded` mode. Collects
    /// per-module failures rather than stopping at the first. The iterator
    /// yields owned atoms so requests do not clone every module name.
    ///
    /// Reference: `lib/kernel/src/code.erl:1319`.
    pub async fn ensure_modules_loaded<I>(
        &self,
        modules: I,
    ) -> Result<EnsureModulesLoadedOutcome, CodeTokioClientError>
    where
        I: IntoIterator<Item = Atom>,
    {
        let reply = self
            .0
            .run_rpc(encode_ensure_modules_loaded_call(modules))
            .await?;
        parse_ensure_modules_loaded_reply(reply).map_err(Into::into)
    }

    // ----- delete -----

    /// Call `code:delete(Module)`.
    ///
    /// **Destructive.** Marks the current code for `module` as old.
    /// Returns `DeleteResult { deleted: false }` if old code already
    /// exists and must be purged first (`purge` / `soft_purge`), or if
    /// `module` is not loaded.
    ///
    /// Reference: `lib/kernel/src/code.erl:702`.
    pub async fn delete(&self, module: &Atom) -> Result<DeleteResult, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_delete_call(module)).await?;
        parse_delete_reply(reply).map_err(Into::into)
    }

    /// Return the peer's BEAM object code for `module`, or `None`.
    pub async fn get_object_code(
        &self,
        module: &Atom,
    ) -> Result<Option<ObjectCode>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_object_code_call(module)).await?;
        parse_get_object_code_reply(reply).map_err(Into::into)
    }

    /// Atomically load every requested module.
    ///
    /// **Destructive.** OTP loads all items together or leaves all modules
    /// unchanged when preparation fails. A local
    /// [`CodeTokioClientError::RpcTimeout`] or
    /// [`CodeTokioClientError::NodeDown`] means this caller stopped
    /// observing the round trip before the reply; the peer may or may not
    /// have completed the load, and the outcome cannot be established from
    /// the interruption alone.
    pub async fn atomic_load(
        &self,
        items: &[AtomicLoadItem],
    ) -> Result<AtomicLoadOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_atomic_load_call(items)).await?;
        parse_atomic_load_reply(reply).map_err(Into::into)
    }

    /// Return EEP-48 documentation using OTP's default source order.
    pub async fn get_doc(&self, module: &Atom) -> Result<DocOutcome, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_doc_call(module)).await?;
        parse_get_doc_reply(reply, "code:get_doc/1").map_err(Into::into)
    }

    /// Return EEP-48 documentation using the requested source order.
    pub async fn get_doc_with_sources(
        &self,
        module: &Atom,
        sources: &[DocSource],
    ) -> Result<DocOutcome, CodeTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_get_doc_with_sources_call(module, sources))
            .await?;
        parse_get_doc_reply(reply, "code:get_doc/2").map_err(Into::into)
    }

    /// Search the peer's code path for module-name clashes.
    ///
    /// Standalone clients can receive `BadRpc` with an `io:terminated`
    /// reason because the report is written through the caller group leader.
    pub async fn clash(&self) -> Result<(), CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_clash_call()).await?;
        parse_clash_reply(reply).map_err(Into::into)
    }

    /// List loaded modules for which the peer's `module_status/1` reports
    /// `modified`.
    ///
    /// OTP reports `modified` when the loaded code's MD5 differs from the
    /// MD5 of the BEAM file it finds for that module on the code path
    /// (`module_changed_on_disk/2`, `lib/kernel/src/code.erl:2120-2122`).
    /// That covers a module whose on-disk file changed since it was loaded,
    /// and equally a module loaded from memory with bytes that differ from
    /// the on-disk file even though the file itself never changed. A
    /// cover-compiled module is reported `modified` whenever a file of that
    /// name exists on the code path, because it has no on-disk BEAM of its
    /// own (`lib/kernel/src/code.erl:2097-2102`). This is the peer's status
    /// classification (`modified_modules/0`), not a verified disk-diff list.
    pub async fn modified_modules(&self) -> Result<Vec<Atom>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_modified_modules_call()).await?;
        parse_modified_modules_reply(reply).map_err(Into::into)
    }

    /// Return runtime debugger metadata for `module`.
    ///
    /// Requires OTP 28.0 or later on the peer (the function's `-doc` marks
    /// it `since OTP 28.0`); older peers answer with a badrpc `undef`.
    pub async fn get_debug_info(&self, module: &Atom) -> Result<DebugInfo, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_debug_info_call(module)).await?;
        parse_get_debug_info_reply(reply).map_err(Into::into)
    }

    /// Compute the module MD5 digest from a BEAM binary's object code.
    ///
    /// The digest is computed from the supplied bytes (`code:module_md5/1`
    /// delegates to `erts_internal:beamfile_module_md5/1`); OTP's
    /// `undefined` reply maps to `None`, returned for a binary without a
    /// decodable module MD5.
    pub async fn module_md5(&self, beam: &[u8]) -> Result<Option<Vec<u8>>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_module_md5_call(beam)).await?;
        parse_module_md5_reply(reply).map_err(Into::into)
    }

    /// Extract a named chunk from a BEAM binary.
    pub async fn get_chunk(
        &self,
        beam: &[u8],
        chunk: &str,
    ) -> Result<Option<Vec<u8>>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_chunk_call(beam, chunk)).await?;
        parse_get_chunk_reply(reply).map_err(Into::into)
    }
}
