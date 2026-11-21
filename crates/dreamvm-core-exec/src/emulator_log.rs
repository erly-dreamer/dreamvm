//! Emulator log events the scheduler raises for a process outside its turn.
//!
//! OTP's emulator reports go to the system logger as
//! `{log, Level, Format, Args, Meta}` with
//! `Meta = #{error_logger => #{emulator => true, tag => error}, gl, pid, time}`
//! (`erts_send_error_term_to_logger`, `utils.c`). The process is no longer
//! running when the scheduler builds them, so the terms are built on a scratch
//! heap and sent detached.

use dreamvm_core_actor::{Actor, DetachedTerm, MaxHeapReached, MaxHeapSize};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_TRUE, AtomTable, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE,
};

/// Builds a term on a private heap.
pub(crate) struct Scratch {
    heap: RegionOwner,
}

impl Scratch {
    pub(crate) fn new() -> Self {
        Self {
            heap: RegionOwner::with_capacity(256, 0),
        }
    }

    fn push(&mut self, words: &[RawWord]) -> usize {
        self.heap.reserve_young(words.len());
        let idx = self.heap.young_top;
        self.heap.young[idx..idx + words.len()].copy_from_slice(words);
        self.heap.young_top = idx + words.len();
        idx
    }

    pub(crate) fn tuple(&mut self, elems: &[RawWord]) -> RawWord {
        let idx = self.push(&[RawWord::tuple_header(elems.len())]);
        self.push(elems);
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }

    pub(crate) fn list(&mut self, items: &[RawWord]) -> RawWord {
        items.iter().rev().fold(RawWord::nil(), |tail, &head| {
            RawWord::direct(TAG_CONS, SPACE_YOUNG, self.push(&[head, tail]))
        })
    }

    fn charlist(&mut self, text: &str) -> RawWord {
        let chars: Vec<RawWord> = text
            .chars()
            .map(|c| RawWord::small(i64::from(u32::from(c))))
            .collect();
        self.list(&chars)
    }

    fn map(&mut self, pairs: &[(RawWord, RawWord)]) -> RawWord {
        // Enough room that the builder never spills: header, keys tuple, values.
        self.heap.reserve_young(2 * pairs.len() + 4);
        match self
            .heap
            .with_heap_mut(|h| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, pairs))
        {
            Some((Ok(map), None)) => map,
            _ => RawWord::nil(),
        }
    }

    pub(crate) fn detach(mut self, term: RawWord) -> DetachedTerm {
        DetachedTerm::from_owner(&mut self.heap, term)
    }
}

/// `Format` of the `max_heap_size` report (`reached_max_heap_size`, `erl_gc.c`).
const MAX_HEAP_FORMAT: &str = "     Process:            ~p \
~n     Context:            maximum heap size reached~n     Max Heap Size:      ~p~n     \
Total Heap Size:    ~p~n     Kill:               ~p~n     Error Logger:       ~p~n     \
Message Queue Len:  ~p~n     GC Info:            ~p~n     Stacktrace:         ~p~n";

/// The `{log, error, Format, Args, Meta}` event OTP logs when `actor` exceeds
/// its `max_heap_size` with `error_logger` set.
///
/// The process is reported without a node name, as on a node that is not
/// alive. Its stacktrace is reported empty.
/// The keys of `process_info(_, garbage_collection_info)`, in the order
/// `erts_process_gc_info` (erl_gc.c) lists them.
pub(crate) const GC_INFO_KEYS: [&str; 11] = [
    "old_heap_block_size",
    "heap_block_size",
    "mbuf_size",
    "recent_size",
    "stack_size",
    "old_heap_size",
    "heap_size",
    "bin_vheap_size",
    "bin_vheap_block_size",
    "bin_old_vheap_size",
    "bin_old_vheap_block_size",
];

/// The [`GC_INFO_KEYS`] values for `heap` with `stack_words` on the stack.
pub(crate) fn gc_info_values(heap: &RegionOwner, stack_words: usize) -> [usize; 11] {
    let bin_words = |bytes: usize| bytes / core::mem::size_of::<RawWord>();
    [
        heap.old.len(),
        heap.heap_block_words(),
        heap.fragment_otp_words(),
        heap.mature_otp_words(),
        stack_words,
        heap.old_heap_words(),
        heap.heap_top_otp_words(),
        bin_words(heap.bin_vheap_young),
        bin_words(heap.bin_vheap_limit),
        bin_words(heap.bin_vheap_old),
        bin_words(heap.bin_old_vheap_limit),
    ]
}

pub(crate) fn max_heap_size_report(
    actor: &Actor,
    setting: MaxHeapSize,
    group_leader: &DetachedTerm,
    atoms: &AtomTable,
) -> DetachedTerm {
    let heap = &actor.exec.heap;
    let reached = actor
        .exec
        .cold_suspended
        .as_ref()
        .and_then(|cold| cold.max_heap_reached)
        .unwrap_or(MaxHeapReached {
            total_words: heap.total_heap_otp_words(),
            new_heap_words: 0,
            new_old_heap_words: 0,
        });
    let total = reached.total_words;
    // The GC info counts the blocks the refused collection would have allocated
    // (`erts_process_gc_info` with its extra block sizes).
    let mut values = gc_info_values(heap, actor.stack_words());
    values[0] += reached.new_old_heap_words;
    values[1] += reached.new_heap_words;
    let gc_info = GC_INFO_KEYS.into_iter().zip(values);
    let small = |n: usize| RawWord::small(i64::try_from(n).unwrap_or(i64::MAX));
    let flag = |b: bool| RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE });

    let mut s = Scratch::new();
    let info: Vec<RawWord> = gc_info
        .map(|(key, value)| s.tuple(&[RawWord::atom(atoms.intern(key)), small(value)]))
        .collect();
    let info = s.list(&info);
    let queue_len = actor.exec.mailbox.unread_len(actor.hot.msg_head);
    let args = s.list(&[
        actor.hot.pid,
        small(setting.size as usize),
        small(total),
        flag(setting.kill),
        flag(true),
        small(queue_len),
        info,
        RawWord::nil(),
    ]);
    let format = s.charlist(MAX_HEAP_FORMAT);
    let group_leader = group_leader.materialize_into(&mut s.heap);
    let event = s.error_event(atoms, format, args, group_leader, actor.hot.pid);
    s.detach(event)
}

/// The `{log, error, Format, Args, Meta}` event OTP logs when `pid` dies of an
/// uncaught error or throw with `exit_value` (`terminate_proc`, `beam_common.c`).
/// `node` names the node when it is alive.
pub(crate) fn uncaught_exception_report(
    pid: RawWord,
    exit_value: &DetachedTerm,
    node: Option<RawWord>,
    group_leader: &DetachedTerm,
    atoms: &AtomTable,
) -> DetachedTerm {
    let mut s = Scratch::new();
    let value = exit_value.materialize_into(&mut s.heap);
    let group_leader = group_leader.materialize_into(&mut s.heap);
    let (format, args) = match node {
        Some(node) => (
            "Error in process ~p on node ~p with exit value:~n~p~n",
            s.list(&[pid, node, value]),
        ),
        None => (
            "Error in process ~p with exit value:~n~p~n",
            s.list(&[pid, value]),
        ),
    };
    let format = s.charlist(format);
    let event = s.error_event(atoms, format, args, group_leader, pid);
    s.detach(event)
}

impl Scratch {
    /// `{log, error, Format, Args, Meta}` with the emulator's error metadata.
    fn error_event(
        &mut self,
        atoms: &AtomTable,
        format: RawWord,
        args: RawWord,
        group_leader: RawWord,
        pid: RawWord,
    ) -> RawWord {
        let error_logger = self.map(&[
            (
                RawWord::atom(atoms.intern("emulator")),
                RawWord::atom(ATOM_TRUE),
            ),
            (
                RawWord::atom(atoms.intern("tag")),
                RawWord::atom(ATOM_ERROR),
            ),
        ]);
        let time_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
        let meta = self.map(&[
            (RawWord::atom(atoms.intern("error_logger")), error_logger),
            (RawWord::atom(atoms.intern("gl")), group_leader),
            (RawWord::atom(atoms.intern("pid")), pid),
            (RawWord::atom(atoms.intern("time")), RawWord::small(time_us)),
        ]);
        self.tuple(&[
            RawWord::atom(atoms.intern("log")),
            RawWord::atom(ATOM_ERROR),
            format,
            args,
            meta,
        ])
    }
}

/// Where emulator log events go: `erlang:system_flag(system_logger, _)`'s pid or
/// registered name, else the process registered as `logger`.
pub(crate) fn system_logger_target(
    code_server: &dreamvm_core_code::CodeServer,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
) -> Option<RawWord> {
    let configured = code_server
        .system_logger
        .load(core::sync::atomic::Ordering::Acquire);
    match RawWord(configured) {
        _ if configured == 0 => dir.whereis_name(atoms.intern("logger")),
        w if w.as_pid().is_some() => Some(w),
        w => w.as_atom().and_then(|name| dir.whereis_name(name)),
    }
}
