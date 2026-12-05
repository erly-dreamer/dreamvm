//! Monotonic `SandboxSurface` capability rings, `128 B` `BifVisibilityMask`, `AllowedModules`,
//! and `SandboxPolicy` governing host-enforced script and isolate execution across all VM
//! dispatch seams.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use crate::registry::{CoreBifRegistry, ReentrantBifSchedule};

/// Bit index (`1023`, `words[15] & (1 << 63)`) in [`BifVisibilityMask`] gating dynamic BIF
/// slots (`>= 1023`, including the `dreamvm dev` slots).
pub const BIF_VISIBILITY_DYNAMIC_BIT: usize = 1023;

/// Maximum static `CoreBifRegistry` slot index represented by dedicated bits (`0..1023`).
pub const BIF_VISIBILITY_MAX_STATIC_SLOTS: usize = 1023;

/// Monotonic capability surface assigned to a VM instance.
///
/// Higher rings strictly expand visibility over lower rings. Every VM BIF, kernel BIF,
/// host-intercept, and inline JIT opcode specifies its minimum required `SandboxSurface`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[repr(u8)]
pub enum SandboxSurface {
    /// Minimal pure-compute script surface: pure data, arithmetic, lists, maps, tuples,
    /// binaries/bitstrings, UTF-8, pattern matching, exceptions, `phash2`, ETF
    /// (`binary_to_term` forced `[safe]`), and pure `json`/`re`/`crypto:hash`/`base64`.
    /// Rejects actors, mailboxes, links/monitors, ETS/persistent_term/atomics/counters,
    /// I/O, OS, code loading, tracing, and node identity.
    PureScript = 0,
    /// Adds bounded isolate-local actors (`self/0`, `spawn*`, `link`, `monitor`, `send`/`!`,
    /// `receive`, timers, process dictionary, monotonic time), still zero I/O or global state.
    SupervisedActors = 1,
    /// Adds quota-charged isolate-private shared state (`ets`, `persistent_term`, `counters`,
    /// `atomics`).
    StatefulIsolate = 2,
    /// Adds host-mediated VFS (`file`/`prim_file`), egress-allowlisted sockets, virtual ports,
    /// host entropy (`crypto:strong_rand_bytes`), and `node/0`.
    VirtualNode = 3,
    /// Full unrestricted OTP node surface (default).
    #[default]
    TrustedNode = 4,
}

impl SandboxSurface {
    /// Decodes a `u8` discriminant into [`SandboxSurface`].
    #[inline]
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::PureScript),
            1 => Some(Self::SupervisedActors),
            2 => Some(Self::StatefulIsolate),
            3 => Some(Self::VirtualNode),
            4 => Some(Self::TrustedNode),
            _ => None,
        }
    }

    /// Returns `true` when message sending (`!` / `erlang:send/2,3`) is permitted.
    #[inline(always)]
    #[must_use]
    pub const fn allows_send(self) -> bool {
        (self as u8) >= (Self::SupervisedActors as u8)
    }

    /// Returns `true` when `erlang:self/0` (inline `ActorHot.pid` read) is permitted.
    #[inline(always)]
    #[must_use]
    pub const fn allows_self(self) -> bool {
        (self as u8) >= (Self::SupervisedActors as u8)
    }

    /// Returns `true` when `erlang:node/0` (inline `JitTurnCtx.local_node_atom` read) is permitted.
    #[inline(always)]
    #[must_use]
    pub const fn allows_node(self) -> bool {
        (self as u8) >= (Self::VirtualNode as u8)
    }

    /// Returns `true` when `erlang:binary_to_term/1,2` must force `[safe]` atom lookup semantics.
    #[inline(always)]
    #[must_use]
    pub const fn forces_safe_binary_to_term(self) -> bool {
        (self as u8) < (Self::SupervisedActors as u8)
    }

    /// Returns `true` when `erlang:system_info/1` must be restricted to safe language constants.
    #[inline(always)]
    #[must_use]
    pub const fn narrows_system_info(self) -> bool {
        (self as u8) < (Self::TrustedNode as u8)
    }
}

/// Exact `128 B` (`[u64; 16]`) per-VM BIF visibility bitmap over all `CoreBifRegistry` slots.
///
/// - Bits `0..1023` map `1:1` to static `CoreBifRegistry` slots.
/// - Bit `1023` (`words[15] & (1 << 63)`) gates dynamic slots (`>= 1023`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct BifVisibilityMask {
    words: [u64; 16],
}

const _: () = assert!(core::mem::size_of::<BifVisibilityMask>() == 128);

/// Canonical all-allowed visibility mask for [`SandboxSurface::TrustedNode`].
pub static TRUSTED_BIF_VISIBILITY_MASK: BifVisibilityMask = BifVisibilityMask::all_allowed();

static SURFACE_VISIBILITY_MASKS: LazyLock<[BifVisibilityMask; 5]> = LazyLock::new(|| {
    [
        build_surface_mask(SandboxSurface::PureScript),
        build_surface_mask(SandboxSurface::SupervisedActors),
        build_surface_mask(SandboxSurface::StatefulIsolate),
        build_surface_mask(SandboxSurface::VirtualNode),
        BifVisibilityMask::all_allowed(),
    ]
});

fn build_surface_mask(surface: SandboxSurface) -> BifVisibilityMask {
    let mut mask = BifVisibilityMask::empty();
    let total = CoreBifRegistry::static_slot_count();
    let limit = total.min(BIF_VISIBILITY_MAX_STATIC_SLOTS);
    for slot in 0..limit {
        if let Some((module, function, arity)) = CoreBifRegistry::slot_mfa(slot)
            && (required_surface_for_mfa(module, function, arity) as u8) <= (surface as u8)
        {
            mask.allow_slot(slot);
        }
    }
    if surface == SandboxSurface::TrustedNode {
        mask.allow_dynamic();
    }
    mask
}

impl Default for BifVisibilityMask {
    #[inline]
    fn default() -> Self {
        Self::all_allowed()
    }
}

impl BifVisibilityMask {
    /// Empty visibility mask (denies every slot).
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self { words: [0u64; 16] }
    }

    /// Full visibility mask (allows every static and dynamic slot).
    #[inline]
    #[must_use]
    pub const fn all_allowed() -> Self {
        Self {
            words: [u64::MAX; 16],
        }
    }

    /// Constructs a mask from raw 64-bit words.
    #[inline]
    #[must_use]
    pub const fn from_words(words: [u64; 16]) -> Self {
        Self { words }
    }

    /// Returns the underlying `[u64; 16]` storage.
    #[inline]
    #[must_use]
    pub const fn words(&self) -> &[u64; 16] {
        &self.words
    }

    /// Precomputed canonical visibility mask for `surface`.
    #[inline]
    #[must_use]
    pub fn for_surface(surface: SandboxSurface) -> &'static Self {
        &SURFACE_VISIBILITY_MASKS[surface as usize]
    }

    /// Returns `true` iff `slot` is permitted by this mask (`O(1)` bit test).
    #[inline(always)]
    #[must_use]
    pub const fn is_slot_allowed(&self, slot: usize) -> bool {
        if slot < BIF_VISIBILITY_MAX_STATIC_SLOTS {
            (self.words[slot >> 6] & (1u64 << (slot & 63))) != 0
        } else {
            (self.words[15] & (1u64 << 63)) != 0
        }
    }

    /// Enables a specific static slot (or the dynamic gate when `slot >= 1023`).
    #[inline]
    pub fn allow_slot(&mut self, slot: usize) {
        if slot < BIF_VISIBILITY_MAX_STATIC_SLOTS {
            self.words[slot >> 6] |= 1u64 << (slot & 63);
        } else {
            self.allow_dynamic();
        }
    }

    /// Disables a specific static slot (or the dynamic gate when `slot >= 1023`).
    #[inline]
    pub fn deny_slot(&mut self, slot: usize) {
        if slot < BIF_VISIBILITY_MAX_STATIC_SLOTS {
            self.words[slot >> 6] &= !(1u64 << (slot & 63));
        } else {
            self.deny_dynamic();
        }
    }

    /// Enables dynamic BIF slots (`>= 1023`).
    #[inline]
    pub fn allow_dynamic(&mut self) {
        self.words[15] |= 1u64 << 63;
    }

    /// Disables dynamic BIF slots (`>= 1023`).
    #[inline]
    pub fn deny_dynamic(&mut self) {
        self.words[15] &= !(1u64 << 63);
    }

    /// Enables all `CoreBifRegistry` slots matching `module:name/arity`.
    pub fn allow_mfa(&mut self, module: &str, name: &str, arity: u8) -> bool {
        let slots = CoreBifRegistry::matching_static_slots(module, name, arity);
        let found = !slots.is_empty();
        for slot in slots {
            self.allow_slot(slot);
        }
        found
    }

    /// Disables all `CoreBifRegistry` slots matching `module:name/arity`.
    pub fn deny_mfa(&mut self, module: &str, name: &str, arity: u8) -> bool {
        let slots = CoreBifRegistry::matching_static_slots(module, name, arity);
        let found = !slots.is_empty();
        for slot in slots {
            self.deny_slot(slot);
        }
        found
    }
}

/// Module-level visibility filter layered alongside [`SandboxSurface`] and [`BifVisibilityMask`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum AllowedModules {
    /// All modules permitted by the active [`SandboxSurface`] may be resolved and called.
    #[default]
    All,
    /// Only explicitly listed external modules (plus core `erlang` BIFs still gated per-MFA
    /// by [`BifVisibilityMask`] and [`required_surface_for_mfa`]) may be called.
    AllowList(BTreeSet<String>),
    /// All modules permitted by the active [`SandboxSurface`] except those in this deny set.
    DenyList(BTreeSet<String>),
}

impl AllowedModules {
    /// Builds an [`AllowedModules::AllowList`] from module names.
    pub fn allow_only<I, S>(modules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::AllowList(modules.into_iter().map(Into::into).collect())
    }

    /// Builds an [`AllowedModules::DenyList`] from module names.
    pub fn deny<I, S>(modules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::DenyList(modules.into_iter().map(Into::into).collect())
    }

    /// Returns `true` if `module` is permitted for external call dispatch under `surface`.
    ///
    /// When `AllowList` is active, `"erlang"` remains callable (subject to per-MFA checks via
    /// [`BifVisibilityMask`] and [`required_surface_for_mfa`]) so core language guards,
    /// arithmetic, and exception handling inside allowlisted user scripts continue to operate.
    #[must_use]
    pub fn allows_module_call(&self, surface: SandboxSurface, module: &str) -> bool {
        if (required_surface_for_module(module) as u8) > (surface as u8) {
            return false;
        }
        match self {
            Self::All => true,
            Self::AllowList(set) => module == "erlang" || set.contains(module),
            Self::DenyList(set) => !set.contains(module),
        }
    }

    /// Returns `true` if `module` should appear in module introspection listings
    /// (`erlang:loaded/0`, `code:all_loaded/0`, `erlang:module_loaded/1`, `erlang:function_exported/3`).
    #[must_use]
    pub fn allows_module_introspection(&self, surface: SandboxSurface, module: &str) -> bool {
        if (required_surface_for_module(module) as u8) > (surface as u8) {
            return false;
        }
        match self {
            Self::All => true,
            Self::AllowList(set) => set.contains(module),
            Self::DenyList(set) => !set.contains(module),
        }
    }

    /// Returns `true` if `erlang:get_module_info/1,2` may inspect `target_module` when called
    /// from `caller_module` under `surface`.
    #[must_use]
    pub fn allows_module_info(
        &self,
        surface: SandboxSurface,
        caller_module: &str,
        target_module: &str,
    ) -> bool {
        if surface == SandboxSurface::TrustedNode && matches!(self, Self::All) {
            return true;
        }
        if target_module == caller_module {
            return match self {
                Self::DenyList(set) => !set.contains(target_module),
                _ => true,
            };
        }
        self.allows_module_introspection(surface, target_module)
    }
}

/// Validation failure returned when combining incompatible sandbox and scheduler preemption
/// settings (such as `SlicePreemptionPolicy::Cooperative` with finite fuel outside `TrustedNode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxPolicyError {
    /// Sandboxed VMs with finite reduction fuel must use preemptive slicing rather than
    /// `SlicePreemptionPolicy::Cooperative`.
    CooperativeUnsupportedWithFuel {
        surface: SandboxSurface,
        max_fuel: Option<u64>,
    },
}

impl core::fmt::Display for SandboxPolicyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CooperativeUnsupportedWithFuel { surface, max_fuel } => write!(
                f,
                "cooperative slice preemption is unsupported on sandbox surface {surface:?} with finite fuel {max_fuel:?}"
            ),
        }
    }
}

impl std::error::Error for SandboxPolicyError {}

/// Complete host-enforced sandbox policy attached to a VM instance (`CodeServer` + scheduler).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxPolicy {
    pub surface: SandboxSurface,
    pub bif_mask: BifVisibilityMask,
    pub allowed_modules: AllowedModules,
    pub max_fuel: Option<u64>,
    /// Permits same-pid reentrant `#[bif(typed)]` (`Async` / `Fiber`) and reentrant native
    /// callables. Defaults to `false` below [`SandboxSurface::TrustedNode`].
    pub allow_reentrant_bifs: bool,
    /// Permits `schedule = "thread"` reentrant `#[bif(typed)]` functions (which spawn bounded
    /// OS worker threads). [`Self::allows_reentrant_schedule`] requires both
    /// `allow_reentrant_bifs` and `allow_reentrant_thread_bifs` for
    /// [`ReentrantBifSchedule::Thread`]. Defaults to `false` below [`SandboxSurface::TrustedNode`].
    pub allow_reentrant_thread_bifs: bool,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::trusted_node()
    }
}

impl SandboxPolicy {
    /// Policy for the given `surface` using its canonical [`BifVisibilityMask`] and
    /// [`AllowedModules::All`].
    #[must_use]
    pub fn for_surface(surface: SandboxSurface) -> Self {
        let trusted = surface == SandboxSurface::TrustedNode;
        Self {
            surface,
            bif_mask: *BifVisibilityMask::for_surface(surface),
            allowed_modules: AllowedModules::All,
            max_fuel: None,
            allow_reentrant_bifs: trusted,
            allow_reentrant_thread_bifs: trusted,
        }
    }

    /// Minimal pure-compute script sandbox policy (`SandboxSurface::PureScript`).
    #[must_use]
    pub fn pure_script() -> Self {
        Self::for_surface(SandboxSurface::PureScript)
    }

    /// Bounded isolate-local actors policy (`SandboxSurface::SupervisedActors`).
    #[must_use]
    pub fn supervised_actors() -> Self {
        Self::for_surface(SandboxSurface::SupervisedActors)
    }

    /// Stateful isolate policy (`SandboxSurface::StatefulIsolate`).
    #[must_use]
    pub fn stateful_isolate() -> Self {
        Self::for_surface(SandboxSurface::StatefulIsolate)
    }

    /// Virtual node policy (`SandboxSurface::VirtualNode`).
    #[must_use]
    pub fn virtual_node() -> Self {
        Self::for_surface(SandboxSurface::VirtualNode)
    }

    /// Full unrestricted OTP node policy (`SandboxSurface::TrustedNode`).
    #[must_use]
    pub fn trusted_node() -> Self {
        Self {
            surface: SandboxSurface::TrustedNode,
            bif_mask: TRUSTED_BIF_VISIBILITY_MASK,
            allowed_modules: AllowedModules::All,
            max_fuel: None,
            allow_reentrant_bifs: true,
            allow_reentrant_thread_bifs: true,
        }
    }

    /// Replaces the module visibility filter.
    #[must_use]
    pub fn with_allowed_modules(mut self, allowed_modules: AllowedModules) -> Self {
        self.allowed_modules = allowed_modules;
        self
    }

    /// Sets an optional finite reduction fuel ceiling.
    #[must_use]
    pub const fn with_max_fuel(mut self, max_fuel: Option<u64>) -> Self {
        self.max_fuel = max_fuel;
        self
    }

    /// Enables or disables same-pid reentrant `#[bif(typed)]` calls (`Async` / `Fiber`)
    /// and acts as the master kill-switch for [`ReentrantBifSchedule::Thread`].
    #[must_use]
    pub const fn with_allow_reentrant_bifs(mut self, allow: bool) -> Self {
        self.allow_reentrant_bifs = allow;
        self
    }

    /// Enables or disables `schedule = "thread"` reentrant `#[bif(typed)]` calls.
    ///
    /// [`Self::allows_reentrant_schedule`] checks
    /// `self.allow_reentrant_bifs && self.allow_reentrant_thread_bifs` for
    /// [`ReentrantBifSchedule::Thread`], so disabling `allow_reentrant_bifs` denies all
    /// reentrant schedules.
    #[must_use]
    pub const fn with_allow_reentrant_thread_bifs(mut self, allow: bool) -> Self {
        self.allow_reentrant_thread_bifs = allow;
        self
    }

    /// Returns `true` when `schedule` is permitted under this policy.
    #[inline]
    #[must_use]
    pub const fn allows_reentrant_schedule(&self, schedule: ReentrantBifSchedule) -> bool {
        match schedule {
            ReentrantBifSchedule::Async | ReentrantBifSchedule::Fiber => self.allow_reentrant_bifs,
            ReentrantBifSchedule::Thread => {
                self.allow_reentrant_bifs && self.allow_reentrant_thread_bifs
            }
        }
    }

    /// Applies a BIF mask customization closure.
    #[must_use]
    pub fn with_mask_override(mut self, f: impl FnOnce(&mut BifVisibilityMask)) -> Self {
        f(&mut self.bif_mask);
        self
    }

    /// Returns `true` if this policy represents an unrestricted `TrustedNode` configuration.
    #[inline]
    #[must_use]
    pub fn is_unrestricted_trusted(&self) -> bool {
        self.surface == SandboxSurface::TrustedNode
            && matches!(self.allowed_modules, AllowedModules::All)
            && self.bif_mask == TRUSTED_BIF_VISIBILITY_MASK
            && self.allow_reentrant_bifs
            && self.allow_reentrant_thread_bifs
    }

    /// Rejects cooperative (unpreempted) slicing when running with finite fuel below `TrustedNode`.
    pub fn validate_preemption(
        &self,
        is_cooperative: bool,
        explicit_has_fuel: bool,
    ) -> Result<(), SandboxPolicyError> {
        let has_fuel = explicit_has_fuel || self.max_fuel.is_some();
        if is_cooperative && has_fuel && self.surface != SandboxSurface::TrustedNode {
            return Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
                surface: self.surface,
                max_fuel: self.max_fuel,
            });
        }
        Ok(())
    }
}

/// Minimum [`SandboxSurface`] required before module `module` is visible for external calls or
/// introspection.
///
/// Modules not in a restricted OTP/host category default to [`SandboxSurface::PureScript`] (so
/// user script modules and pure stdlib helpers remain callable unless gated by `AllowedModules`).
#[must_use]
pub fn required_surface_for_module(module: &str) -> SandboxSurface {
    match module {
        // Ring 4: Full OTP node / loader / kernel / debug / trace / distribution / host control.
        "os"
        | "code"
        | "code_server"
        | "init"
        | "application"
        | "application_controller"
        | "error_handler"
        | "erl_debugger"
        | "erl_tracer"
        | "erl_ddll"
        | "erts_debug"
        | "erts_literal_area_collector"
        | "erts_trace_cleaner"
        | "erts_code_purger"
        | "net_kernel"
        | "net_adm"
        | "global"
        | "rpc"
        | "pg"
        | "dist_util"
        | "erl_epmd"
        | "shell"
        | "user"
        | "standard_error"
        | "group"
        | "dreamvm"
        | "dreamvm_native"
        | "dreamvm_debug"
        | "dreamvm_sim"
        | "dreamvm_internal"
        | "dreamvm_grain"
        | "__dreamvm_host"
        | "prim_tty" => SandboxSurface::TrustedNode,

        // Ring 3: Virtualized I/O, filesystem, networking, host metrics, and logging.
        "file" | "prim_file" | "filename" | "filelib" | "inet" | "prim_inet" | "prim_socket"
        | "prim_net" | "net" | "socket" | "gen_tcp" | "gen_udp" | "gen_sctp" | "ssl" | "httpc"
        | "httpd" | "io" | "dreamvm_user_io" | "os_mon" | "memsup" | "cpu_sup" | "disksup"
        | "logger" => SandboxSurface::VirtualNode,

        // Ring 2: Isolate-private mutable shared tables and atomics.
        "ets" | "persistent_term" | "counters" | "atomics" | "dets" | "mnesia" => {
            SandboxSurface::StatefulIsolate
        }

        // Ring 1: OTP concurrency/supervision behaviors and timers.
        "proc_lib" | "gen" | "gen_server" | "gen_statem" | "gen_event" | "supervisor" | "sys"
        | "timer" => SandboxSurface::SupervisedActors,

        // Ring 0: User code and pure modules (individual MFAs inside `erlang`, `crypto`,
        // `erts_internal`, etc. are additionally checked by `required_surface_for_mfa`).
        _ => SandboxSurface::PureScript,
    }
}

/// Minimum [`SandboxSurface`] required for `(module, function, arity)` across all 4 VM BIF
/// dispatch tables (`CoreBifRegistry`, `try_eval_kernel_bif`, `classify_host_intercept`, and
/// `BIF_SLOT_ERL_SPECIAL_*`).
///
/// Uses fail-closed defaults for privileged/host modules (`erlang`, `erts_internal`, `crypto`).
#[must_use]
pub fn required_surface_for_mfa(module: &str, function: &str, arity: u8) -> SandboxSurface {
    match module {
        "erlang" => required_surface_for_erlang_mfa(function, arity),
        "erts_internal" => required_surface_for_erts_internal_mfa(function, arity),
        "crypto" => required_surface_for_crypto_mfa(function, arity),
        "records" => match (function, arity) {
            ("get", 2) | ("update", 4) | ("create", 3 | 4) | ("is_exported", 1) => {
                SandboxSurface::PureScript
            }
            _ => SandboxSurface::PureScript,
        },
        // Pure stdlib and codec BIFs allowed under `PureScript`.
        "lists" | "maps" | "binary" | "math" | "unicode" | "re" | "json" | "jiffy" | "base64"
        | "zlib" | "zstd" | "asn1rt_nif" | "prim_buffer" | "password" => SandboxSurface::PureScript,
        _ => required_surface_for_module(module),
    }
}

fn required_surface_for_erlang_mfa(function: &str, arity: u8) -> SandboxSurface {
    match (function, arity) {
        // Pure arithmetic, bitwise, boolean, and comparison operators.
        ("+" | "-", 1 | 2)
        | ("*" | "/" | "div" | "rem" | "band" | "bor" | "bxor" | "bsl" | "bsr", 2)
        | ("bnot" | "not", 1)
        | ("and" | "or" | "xor" | "==" | "/=" | "=:=" | "=/=" | "<" | "=<" | ">" | ">=", 2)
        | ("++" | "--" | "append" | "subtract", 2)
        | ("abs" | "trunc" | "round" | "floor" | "ceil" | "float", 1)
        | ("max" | "min", 2) => SandboxSurface::PureScript,

        // Pure type guards & predicates.
        (
            "is_atom" | "is_binary" | "is_bitstring" | "is_boolean" | "is_float" | "is_list"
            | "is_map" | "is_number" | "is_pid" | "is_port" | "is_reference" | "is_tuple",
            1,
        )
        | ("is_integer", 1 | 3)
        | ("is_function", 1 | 2)
        | ("is_record", 1..=3)
        | ("is_map_key", 2) => SandboxSurface::PureScript,

        // Pure term, tuple, binary, iolist, map, conversion, hash, and safe ETF operations.
        (
            "hd"
            | "tl"
            | "length"
            | "size"
            | "tuple_size"
            | "byte_size"
            | "bit_size"
            | "map_size"
            | "tuple_to_list"
            | "list_to_tuple"
            | "iolist_size"
            | "iolist_to_binary"
            | "iolist_to_iovec"
            | "list_to_binary"
            | "list_to_bitstring"
            | "bitstring_to_list"
            | "atom_to_list"
            | "list_to_existing_atom"
            | "binary_to_float"
            | "list_to_float"
            | "md5"
            | "md5_final"
            | "crc32"
            | "adler32",
            1,
        )
        | ("md5_init", 0)
        | ("md5_update" | "crc32" | "adler32" | "split_binary" | "map_get" | "element", 2)
        | ("crc32_combine" | "adler32_combine" | "setelement" | "insert_element", 3)
        | ("make_tuple" | "append_element" | "delete_element", 2)
        | ("make_tuple", 3)
        | ("binary_part" | "integer_to_binary" | "integer_to_list", 2)
        | ("binary_part", 3)
        | ("integer_to_binary" | "integer_to_list" | "binary_to_integer" | "list_to_integer", 1)
        | ("binary_to_integer" | "list_to_integer", 2)
        | ("binary_to_list", 1 | 3)
        | (
            "atom_to_binary" | "binary_to_existing_atom" | "float_to_binary" | "float_to_list",
            1 | 2,
        )
        | ("phash" | "hash", 2)
        | ("phash2", 1 | 2)
        | ("decode_packet", 3)
        | ("term_to_binary" | "term_to_iovec" | "binary_to_term" | "external_size", 1 | 2)
        | (
            "posixtime_to_universaltime"
            | "universaltime_to_posixtime"
            | "universaltime_to_localtime",
            1,
        ) => SandboxSurface::PureScript,

        // Pure exceptions, fun meta, and Seam-4/Seam-5 runtime-enforced reflection/apply.
        ("yield", 0)
        | ("throw" | "bump_reductions" | "fun_to_list" | "fun_info_mfa", 1)
        | ("error", 1..=3)
        | ("exit", 1)
        | ("nif_error", 1 | 2)
        | ("raise", 3)
        | ("apply", 2 | 3)
        | ("make_fun" | "function_exported" | "is_builtin", 3)
        | ("module_loaded" | "system_info", 1)
        | ("fun_info" | "get_module_info", 1 | 2) => SandboxSurface::PureScript,

        // Ring 1: Isolate-local actors, mailboxes, links, monitors, timers, pdict, time, refs.
        ("self" | "registered" | "processes" | "make_ref" | "group_leader", 0)
        | (
            "monotonic_time" | "system_time" | "time_offset" | "timestamp" | "now" | "date"
            | "time" | "localtime" | "universaltime" | "unique_integer",
            0,
        )
        | (
            "monotonic_time" | "system_time" | "time_offset" | "unique_integer" | "garbage_collect",
            1,
        )
        | ("garbage_collect", 0)
        | (
            "spawn"
            | "spawn_link"
            | "spawn_monitor"
            | "unlink"
            | "unalias"
            | "unregister"
            | "whereis"
            | "is_process_alive"
            | "pid_to_list"
            | "list_to_pid"
            | "ref_to_list"
            | "list_to_atom"
            | "spawn_request_abandon",
            1,
        )
        | ("alias" | "get" | "get_keys" | "erase" | "processes_iterator", 0)
        | ("alias" | "get" | "get_keys" | "erase" | "demonitor" | "link" | "binary_to_atom", 1)
        | (
            "binary_to_atom" | "send" | "!" | "spawn_opt" | "link" | "monitor" | "demonitor"
            | "register" | "exit" | "exit_signal" | "group_leader" | "put" | "process_info"
            | "process_flag" | "cancel_timer" | "read_timer",
            2,
        )
        | ("process_info", 1)
        | ("cancel_timer" | "read_timer", 1)
        | (
            "send" | "spawn" | "spawn_link" | "spawn_monitor" | "monitor" | "exit" | "exit_signal"
            | "process_flag" | "send_after" | "start_timer" | "hibernate",
            3,
        )
        | ("hibernate", 0)
        | ("spawn_opt" | "send_after" | "start_timer", 4) => SandboxSurface::SupervisedActors,

        // Ring 3: Virtual node identity, console display, host TZ conversion.
        ("node", 0 | 1)
        | ("is_alive", 0)
        | ("nodes", 0..=2)
        | ("display" | "display_string", 1)
        | ("display_string", 2)
        | ("localtime_to_universaltime", 1 | 2) => SandboxSurface::VirtualNode,

        // Ring 4 (fail-closed): halt, ports, code loading, tracing, distribution, memory/stats.
        _ => SandboxSurface::TrustedNode,
    }
}

fn required_surface_for_erts_internal_mfa(function: &str, arity: u8) -> SandboxSurface {
    match (function, arity) {
        ("cmp_term", 2)
        | ("term_to_string", 1 | 2)
        | ("map_next", 3)
        | ("term_type" | "map_to_tuple_keys" | "map_hashmap_children" | "mc_refill", 1)
        | ("mc_iterator", 1)
        | ("list_to_integer", 2) => SandboxSurface::PureScript,

        ("time_unit" | "perf_counter_unit" | "schedulers_state", 0)
        | ("spawn_init" | "spawn_system_process", 3)
        | ("group_leader", 2 | 3)
        | ("is_system_process" | "processes_next" | "check_process_code", 1)
        | ("suspend_process", 2) => SandboxSurface::SupervisedActors,

        ("atomics_new", 2)
        | ("counters_new" | "counters_info", 1)
        | ("counters_get", 2)
        | ("counters_add" | "counters_put", 3)
        | ("erase_persistent_terms", 0) => SandboxSurface::StatefulIsolate,

        ("open_port", 2) | ("port_command", 2 | 3) | ("port_info", 1 | 2) | ("port_close", 1) => {
            SandboxSurface::TrustedNode
        }

        _ => SandboxSurface::TrustedNode,
    }
}

fn required_surface_for_crypto_mfa(function: &str, arity: u8) -> SandboxSurface {
    match (function, arity) {
        // Pure hashing, MAC, AEAD/stream ciphers, KDF, key-exchange math, algorithm introspection.
        ("hash_nif" | "hash_update_nif" | "hash_final_xof_nif" | "ng_crypto_update_nif", 2)
        | (
            "hash_init_nif"
            | "hash_final_nif"
            | "ng_crypto_final_nif"
            | "ng_crypto_get_data_nif"
            | "hash_info"
            | "cipher_info_nif",
            1,
        )
        | ("ng_crypto_init_nif" | "aead_cipher_init_nif" | "aead_cipher_nif" | "mac_nif", 4)
        | ("ng_crypto_one_time_nif" | "pbkdf2_hmac_nif" | "pkey_sign_nif", 5)
        | ("aead_cipher_nif", 7)
        | ("pkey_verify_nif" | "pkey_crypt_nif", 6)
        | ("hash_equals_nif" | "do_exor", 2)
        | (
            "hash_algorithms"
            | "pubkey_algorithms"
            | "cipher_algorithms"
            | "kem_algorithms_nif"
            | "mac_algorithms"
            | "curve_algorithms"
            | "rsa_opts_algorithms"
            | "info_fips",
            0,
        )
        | ("mod_exp_nif", 4)
        | (
            "dh_compute_key_nif"
            | "ecdh_compute_key_nif"
            | "evp_compute_key_nif"
            | "decapsulate_key_nif",
            3,
        )
        // Public Erlang-style `crypto` entrypoints.
        | ("hash" | "hash_update" | "hash_xof" | "hash_equals" | "exor", 2)
        | ("hash_init" | "hash_final" | "mac_final" | "supports", 1)
        | ("supports", 0)
        | ("mac_init" | "mac_update", 2..=3)
        | ("mac", 4)
        | ("crypto_one_time", 4 | 5)
        | ("crypto_one_time_aead", 6 | 7)
        | ("pbkdf2_hmac", 5) => SandboxSurface::PureScript,

        // Host CSPRNG & key generation require `VirtualNode`.
        (
            "strong_rand_bytes_nif"
            | "strong_rand_range_nif"
            | "strong_rand_bytes",
            1,
        )
        | (
            "rand_uniform_nif"
            | "rand_uniform"
            | "rsa_generate_key_nif"
            | "ec_generate_key_nif"
            | "evp_generate_key_nif"
            | "encapsulate_key_nif",
            2,
        )
        | ("generate_key", 2 | 3)
        | ("dh_generate_key_nif", 4) => SandboxSurface::VirtualNode,

        // Global FIPS state mutation and unlisted crypto entries require `TrustedNode`.
        _ => SandboxSurface::TrustedNode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bif_visibility_mask_is_exact_128_bytes_and_covers_all_static_slots() {
        assert_eq!(core::mem::size_of::<BifVisibilityMask>(), 128);
        assert_eq!(core::mem::align_of::<BifVisibilityMask>(), 8);
        let static_count = CoreBifRegistry::static_slot_count();
        assert!(
            static_count <= BIF_VISIBILITY_MAX_STATIC_SLOTS,
            "static CoreBifRegistry slot count {static_count} exceeded 1023-slot 128 B mask budget"
        );
    }

    #[test]
    fn surface_masks_are_monotonic_and_enforce_tier_boundaries() {
        let m0 = BifVisibilityMask::for_surface(SandboxSurface::PureScript);
        let m1 = BifVisibilityMask::for_surface(SandboxSurface::SupervisedActors);
        let m2 = BifVisibilityMask::for_surface(SandboxSurface::StatefulIsolate);
        let m3 = BifVisibilityMask::for_surface(SandboxSurface::VirtualNode);
        let m4 = BifVisibilityMask::for_surface(SandboxSurface::TrustedNode);

        for word_idx in 0..16 {
            assert_eq!(m0.words[word_idx] & !m1.words[word_idx], 0);
            assert_eq!(m1.words[word_idx] & !m2.words[word_idx], 0);
            assert_eq!(m2.words[word_idx] & !m3.words[word_idx], 0);
            assert_eq!(m3.words[word_idx] & !m4.words[word_idx], 0);
        }

        // Pure core BIFs enabled on PureScript.
        for (m, f, a) in [
            ("erlang", "hd", 1),
            ("erlang", "phash2", 2),
            ("erlang", "iolist_to_binary", 1),
            ("lists", "reverse", 2),
            ("maps", "put", 3),
            ("binary", "part", 3),
        ] {
            let slot = CoreBifRegistry::resolve_by_names(m, f, a).expect("slot");
            assert!(
                m0.is_slot_allowed(slot),
                "{m}:{f}/{a} must be on PureScript"
            );
        }

        // `self/0` and `make_ref/0` excluded in PureScript, enabled in SupervisedActors.
        for f in ["self", "make_ref"] {
            let slot = CoreBifRegistry::resolve_by_names("erlang", f, 0).expect("slot");
            assert!(
                !m0.is_slot_allowed(slot),
                "erlang:{f}/0 blocked on PureScript"
            );
            assert!(
                m1.is_slot_allowed(slot),
                "erlang:{f}/0 allowed on SupervisedActors"
            );
        }

        // `ets:*` is registered by `dreamvm-ets`, which this crate does not link,
        // and needs StatefulIsolate.
        assert_eq!(CoreBifRegistry::resolve_by_names("ets", "new", 2), None);
        assert_eq!(
            required_surface_for_mfa("ets", "new", 2),
            SandboxSurface::StatefulIsolate
        );
        // Scope: this assertion covers only the static slots this crate
        // links, and none of them classify in the VirtualNode band, so the
        // StatefulIsolate and VirtualNode masks are identical here. The
        // interpreter's VirtualNode seam (`node/0` is handler dispatch, not
        // a static slot) is separate coverage in dreamvm-core-exec.

        // Every slot at or above the static range shares the dynamic gate bit, which is
        // disabled below TrustedNode. `sample_dynamic_slot` is a representative value, not
        // the registry's current dynamic base.
        let sample_dynamic_slot = 1 << 22;
        assert!(!m0.is_slot_allowed(1023));
        assert!(!m3.is_slot_allowed(sample_dynamic_slot));
        assert!(m4.is_slot_allowed(sample_dynamic_slot));

        // DREAM internal/native host namespaces require TrustedNode.
        for mod_name in [
            "dreamvm",
            "dreamvm_native",
            "dreamvm_debug",
            "dreamvm_sim",
            "dreamvm_internal",
            "dreamvm_grain",
            "__dreamvm_host",
        ] {
            assert_eq!(
                required_surface_for_module(mod_name),
                SandboxSurface::TrustedNode,
                "{mod_name} must require TrustedNode"
            );
        }
    }

    #[test]
    fn erlang_yield_surface_matches_canonical_arity_zero() {
        assert_eq!(
            required_surface_for_mfa("erlang", "yield", 0),
            SandboxSurface::PureScript
        );
        assert_eq!(
            required_surface_for_mfa("erlang", "yield", 1),
            SandboxSurface::TrustedNode
        );
    }

    #[test]
    fn sandbox_policy_rejects_cooperative_with_fuel_below_trusted_node() {
        // Policy max_fuel alone rejects cooperative slicing below TrustedNode.
        let with_policy_fuel = SandboxPolicy::pure_script().with_max_fuel(Some(10_000));
        assert!(matches!(
            with_policy_fuel.validate_preemption(true, false),
            Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
                surface: SandboxSurface::PureScript,
                max_fuel: Some(10_000),
            })
        ));
        assert!(with_policy_fuel.validate_preemption(false, false).is_ok());

        // Caller-supplied explicit fuel alone rejects cooperative slicing below TrustedNode.
        let no_policy_fuel = SandboxPolicy::pure_script().with_max_fuel(None);
        assert!(matches!(
            no_policy_fuel.validate_preemption(true, true),
            Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
                surface: SandboxSurface::PureScript,
                max_fuel: None,
            })
        ));
        assert!(no_policy_fuel.validate_preemption(false, true).is_ok());
        assert!(no_policy_fuel.validate_preemption(true, false).is_ok());

        // TrustedNode permits cooperative slicing with finite fuel.
        assert!(
            SandboxPolicy::trusted_node()
                .validate_preemption(true, true)
                .is_ok()
        );
    }

    #[test]
    fn reentrant_bif_policy_defaults_and_schedule_matrix() {
        for surface in [
            SandboxSurface::PureScript,
            SandboxSurface::SupervisedActors,
            SandboxSurface::StatefulIsolate,
            SandboxSurface::VirtualNode,
        ] {
            let p = SandboxPolicy::for_surface(surface);
            assert!(!p.allow_reentrant_bifs);
            assert!(!p.allow_reentrant_thread_bifs);
            assert!(!p.allows_reentrant_schedule(ReentrantBifSchedule::Async));
            assert!(!p.allows_reentrant_schedule(ReentrantBifSchedule::Fiber));
            assert!(!p.allows_reentrant_schedule(ReentrantBifSchedule::Thread));
        }

        let trusted = SandboxPolicy::trusted_node();
        assert!(trusted.allow_reentrant_bifs);
        assert!(trusted.allow_reentrant_thread_bifs);
        assert!(trusted.is_unrestricted_trusted());
        assert!(trusted.allows_reentrant_schedule(ReentrantBifSchedule::Async));
        assert!(trusted.allows_reentrant_schedule(ReentrantBifSchedule::Fiber));
        assert!(trusted.allows_reentrant_schedule(ReentrantBifSchedule::Thread));
        assert_eq!(
            SandboxPolicy::for_surface(SandboxSurface::TrustedNode),
            trusted
        );

        assert!(
            !trusted
                .clone()
                .with_allow_reentrant_bifs(false)
                .is_unrestricted_trusted()
        );
        assert!(
            !trusted
                .with_allow_reentrant_thread_bifs(false)
                .is_unrestricted_trusted()
        );

        let async_fiber_only = SandboxPolicy::pure_script().with_allow_reentrant_bifs(true);
        assert!(async_fiber_only.allows_reentrant_schedule(ReentrantBifSchedule::Async));
        assert!(async_fiber_only.allows_reentrant_schedule(ReentrantBifSchedule::Fiber));
        assert!(!async_fiber_only.allows_reentrant_schedule(ReentrantBifSchedule::Thread));

        // Thread flag alone does not bypass `allow_reentrant_bifs == false`.
        let thread_without_master =
            SandboxPolicy::pure_script().with_allow_reentrant_thread_bifs(true);
        assert!(!thread_without_master.allows_reentrant_schedule(ReentrantBifSchedule::Async));
        assert!(!thread_without_master.allows_reentrant_schedule(ReentrantBifSchedule::Fiber));
        assert!(!thread_without_master.allows_reentrant_schedule(ReentrantBifSchedule::Thread));

        let all_enabled = thread_without_master.with_allow_reentrant_bifs(true);
        assert!(all_enabled.allows_reentrant_schedule(ReentrantBifSchedule::Thread));
    }
}
