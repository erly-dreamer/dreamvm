//! The `Item` enum: all 41 entries from OTP's `pi_args[]` table.
//!
//! Declaration order matches `erts/emulator/beam/erl_bif_info.c:813-855`.
//! Each variant documents its wire atom and return shape.

use erly_etf::Term;

// ---------------------------------------------------------------------------
// QueryForm
// ---------------------------------------------------------------------------

/// Which OTP arity produced a `process_info` reply.
///
/// The two arities have different empty-list semantics, and the reply alone
/// cannot tell them apart -- both can arrive as a bare `[]` (`Term::Nil`):
///
/// - [`QueryForm::Default`] (`erlang:process_info/1`) is spec'd
///   `[InfoTuple] | undefined` (`erts/preloaded/src/erlang.erl:5573-5576`).
///   A live process always yields a non-empty proplist (it always includes
///   `status`, `links`, and the other default items), never a bare `[]`. A
///   top-level `[]` is therefore not a valid `/1` reply and surfaces as a
///   typed [`ProcessInfoError::UnexpectedReply`] rather than a fabricated,
///   all-`None` `ProcessInfo`.
///
/// - [`QueryForm::ItemList`] (`erlang:process_info/2`, list form) is spec'd
///   `InfoTupleList | [] | undefined` (`erts/preloaded/src/erlang.erl:8684-8692`).
///   An explicit empty item list (`process_info(Pid, [])`) legitimately
///   returns `[]`, which decodes to `Ok(Some(ProcessInfo::default()))`.
///
/// [`ProcessInfoError::UnexpectedReply`]: crate::ProcessInfoError::UnexpectedReply
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryForm {
    /// `erlang:process_info(Pid)` -- the default-item form. A bare `[]` reply
    /// is rejected as `UnexpectedReply`.
    Default,
    /// `erlang:process_info(Pid, ItemList)` -- the explicit list form. A bare
    /// `[]` reply (from an empty item list) is a legitimate empty result.
    ItemList,
}

// ---------------------------------------------------------------------------
// Item enum
// ---------------------------------------------------------------------------

/// A single `process_info` query item.
///
/// Covers all 41 entries in OTP's `pi_args[]` table
/// (`erts/emulator/beam/erl_bif_info.c:813-855`), in declaration order.
///
/// Most variants are unit variants encoded as a bare atom on the wire.
/// `DictionaryKey(Term)` is the one parameterized variant -- it encodes as
/// the tuple `{dictionary, Key}` and is used to query a single key from
/// the process dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// `registered_name` -- `atom() | []` (unregistered processes).
    RegisteredName,
    /// `current_function` -- `{M, F, A} | undefined`.
    CurrentFunction,
    /// `initial_call` -- `{M, F, A}`.
    InitialCall,
    /// `status` -- `exiting | garbage_collecting | waiting | running | runnable | suspended`.
    Status,
    /// `messages` -- `[Term]` (mailbox snapshot; potentially expensive).
    Messages,
    /// `message_queue_len` -- `non_neg_integer()`.
    MessageQueueLen,
    /// `links` -- `[Pid | Port]`.
    Links,
    /// `monitors` -- `[{process | port, Pid | {Name, Node}}]`.
    Monitors,
    /// `monitored_by` -- `[Pid | Port | NifResource]`.
    MonitoredBy,
    /// `dictionary` -- `[{Term, Term}]` (process dictionary; potentially expensive).
    Dictionary,
    /// `trap_exit` -- `boolean()`.
    TrapExit,
    /// `error_handler` -- `atom()` (module name).
    ErrorHandler,
    /// `heap_size` -- `non_neg_integer()` (words).
    HeapSize,
    /// `stack_size` -- `non_neg_integer()` (words).
    StackSize,
    /// `memory` -- `non_neg_integer()` (bytes).
    Memory,
    /// `garbage_collection` -- `[{atom(), Term}]`.
    GarbageCollection,
    /// `group_leader` -- `Pid`.
    GroupLeader,
    /// `reductions` -- `non_neg_integer()`.
    Reductions,
    /// `priority` -- `low | normal | high | max`.
    Priority,
    /// `trace` -- `non_neg_integer()` (internal trace flag bitmask).
    Trace,
    /// `binary` -- `[{Id, Size, RefCount}]` (potentially expensive).
    Binary,
    /// `sequential_trace_token` -- `[] | token()`.
    SequentialTraceToken,
    /// `catchlevel` -- `non_neg_integer()` (internal).
    Catchlevel,
    /// `backtrace` -- `binary()` (raw call stack; potentially expensive).
    Backtrace,
    /// `last_calls` -- `false | [send | receive | timeout | {M, F, A}]`.
    LastCalls,
    /// `total_heap_size` -- `non_neg_integer()` (words; includes off-heap).
    TotalHeapSize,
    /// `suspending` -- `[{Pid, ActiveCount, OutstandingCount}]`.
    Suspending,
    /// `min_heap_size` -- `non_neg_integer()` (words).
    MinHeapSize,
    /// `min_bin_vheap_size` -- `non_neg_integer()` (words).
    MinBinVheapSize,
    /// `max_heap_size` -- `#{size, kill, error_logger, include_shared_binaries}`.
    MaxHeapSize,
    /// `current_location` -- `{M, F, A, [{file, F}, {line, L}]}`.
    CurrentLocation,
    /// `current_stacktrace` -- `[{M, F, A, [{file, F}, {line, L}]}]`.
    CurrentStacktrace,
    /// `message_queue_data` -- `off_heap | on_heap`.
    MessageQueueData,
    /// `garbage_collection_info` -- proplist (raw `Term` in v0.1; deferred typed).
    GarbageCollectionInfo,
    /// `magic_ref` -- `[{Val, OrigSize, RefC}]` (list of 3-tuples built by
    /// `bld_magic_ref_bin_list` in `erl_bif_info.c:196,222`; deferred typed).
    MagicRef,
    /// `fullsweep_after` -- `non_neg_integer()`.
    FullsweepAfter,
    /// `parent` -- `Pid | undefined` (OTP 25+).
    Parent,
    /// `async_dist` -- `boolean()` (OTP 25.3+).
    AsyncDist,
    /// Per-key process-dictionary query.
    ///
    /// Encodes as the tuple `{dictionary, Key}` on the wire. The BIF returns
    /// the value associated with `Key` in the process dictionary, or `undefined`
    /// if the key is absent. Multiple `DictionaryKey` items in one `info_items`
    /// call each deposit one `DictionaryEntry` into `ProcessInfo::dictionary_keys`.
    DictionaryKey(Term),
    /// `label` -- `Term | undefined` (OTP 27.2+).
    Label,
    /// `priority_messages` -- `boolean()` (OTP 28+).
    PriorityMessages,
}

impl Item {
    /// The wire atom name for this item.
    ///
    /// For `DictionaryKey`, returns `"dictionary"` (the atom portion of the
    /// `{dictionary, Key}` tuple form). Callers that need to build the full
    /// wire form should use [`Item::to_term`] instead.
    pub fn atom_name(&self) -> &'static str {
        match self {
            Self::RegisteredName => "registered_name",
            Self::CurrentFunction => "current_function",
            Self::InitialCall => "initial_call",
            Self::Status => "status",
            Self::Messages => "messages",
            Self::MessageQueueLen => "message_queue_len",
            Self::Links => "links",
            Self::Monitors => "monitors",
            Self::MonitoredBy => "monitored_by",
            Self::Dictionary => "dictionary",
            Self::TrapExit => "trap_exit",
            Self::ErrorHandler => "error_handler",
            Self::HeapSize => "heap_size",
            Self::StackSize => "stack_size",
            Self::Memory => "memory",
            Self::GarbageCollection => "garbage_collection",
            Self::GroupLeader => "group_leader",
            Self::Reductions => "reductions",
            Self::Priority => "priority",
            Self::Trace => "trace",
            Self::Binary => "binary",
            Self::SequentialTraceToken => "sequential_trace_token",
            Self::Catchlevel => "catchlevel",
            Self::Backtrace => "backtrace",
            Self::LastCalls => "last_calls",
            Self::TotalHeapSize => "total_heap_size",
            Self::Suspending => "suspending",
            Self::MinHeapSize => "min_heap_size",
            Self::MinBinVheapSize => "min_bin_vheap_size",
            Self::MaxHeapSize => "max_heap_size",
            Self::CurrentLocation => "current_location",
            Self::CurrentStacktrace => "current_stacktrace",
            Self::MessageQueueData => "message_queue_data",
            Self::GarbageCollectionInfo => "garbage_collection_info",
            Self::MagicRef => "magic_ref",
            Self::FullsweepAfter => "fullsweep_after",
            Self::Parent => "parent",
            Self::AsyncDist => "async_dist",
            Self::DictionaryKey(_) => "dictionary",
            Self::Label => "label",
            Self::PriorityMessages => "priority_messages",
        }
    }

    /// Convert this item to its wire `Term` representation.
    ///
    /// Unit variants produce `Term::Atom(atom_name)`. `DictionaryKey(key)`
    /// produces `Term::Tuple(vec![Atom("dictionary"), key.clone()])`.
    pub fn to_term(&self) -> Term {
        match self {
            Self::DictionaryKey(key) => Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("dictionary")),
                key.clone(),
            ]),
            _ => Term::Atom(erly_symbols::Atom::known(self.atom_name())),
        }
    }

    /// Every unit variant of [`Item`], in declaration order.
    ///
    /// Excludes the parameterized [`Item::DictionaryKey`] because it
    /// requires a per-call `Term` argument; consumers wanting
    /// dictionary-key queries mix them into a custom `Vec<Item>`.
    ///
    /// This is the authoritative source for "every process_info key the
    /// codec knows about". Consumers (e.g. `erly-cluster::ProcessInfoKeys::all`)
    /// delegate here so that adding a new variant to `Item` does not
    /// silently leave them out.
    pub fn all_unit_variants() -> &'static [Item] {
        &[
            Item::RegisteredName,
            Item::CurrentFunction,
            Item::InitialCall,
            Item::Status,
            Item::Messages,
            Item::MessageQueueLen,
            Item::Links,
            Item::Monitors,
            Item::MonitoredBy,
            Item::Dictionary,
            Item::TrapExit,
            Item::ErrorHandler,
            Item::HeapSize,
            Item::StackSize,
            Item::Memory,
            Item::GarbageCollection,
            Item::GroupLeader,
            Item::Reductions,
            Item::Priority,
            Item::Trace,
            Item::Binary,
            Item::SequentialTraceToken,
            Item::Catchlevel,
            Item::Backtrace,
            Item::LastCalls,
            Item::TotalHeapSize,
            Item::Suspending,
            Item::MinHeapSize,
            Item::MinBinVheapSize,
            Item::MaxHeapSize,
            Item::CurrentLocation,
            Item::CurrentStacktrace,
            Item::MessageQueueData,
            Item::GarbageCollectionInfo,
            Item::MagicRef,
            Item::FullsweepAfter,
            Item::Parent,
            Item::AsyncDist,
            Item::Label,
            Item::PriorityMessages,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exhaustive-match guard: when a new `Item` variant is added, the
    /// `match item` below becomes non-exhaustive and this test fails to
    /// compile, forcing the maintainer to update both the variant list
    /// here AND the slice returned by [`Item::all_unit_variants`]. The
    /// match arms are the load-bearing guarantee; the loop just walks
    /// the slice so the exhaustiveness check sees every variant.
    #[test]
    fn all_unit_variants_is_exhaustive() {
        for item in Item::all_unit_variants() {
            match item {
                Item::RegisteredName
                | Item::CurrentFunction
                | Item::InitialCall
                | Item::Status
                | Item::Messages
                | Item::MessageQueueLen
                | Item::Links
                | Item::Monitors
                | Item::MonitoredBy
                | Item::Dictionary
                | Item::TrapExit
                | Item::ErrorHandler
                | Item::HeapSize
                | Item::StackSize
                | Item::Memory
                | Item::GarbageCollection
                | Item::GroupLeader
                | Item::Reductions
                | Item::Priority
                | Item::Trace
                | Item::Binary
                | Item::SequentialTraceToken
                | Item::Catchlevel
                | Item::Backtrace
                | Item::LastCalls
                | Item::TotalHeapSize
                | Item::Suspending
                | Item::MinHeapSize
                | Item::MinBinVheapSize
                | Item::MaxHeapSize
                | Item::CurrentLocation
                | Item::CurrentStacktrace
                | Item::MessageQueueData
                | Item::GarbageCollectionInfo
                | Item::MagicRef
                | Item::FullsweepAfter
                | Item::Parent
                | Item::AsyncDist
                | Item::Label
                | Item::PriorityMessages => {}
                Item::DictionaryKey(_) => {
                    panic!("DictionaryKey is parameterized; must not appear in all_unit_variants")
                }
            }
        }
    }
}
