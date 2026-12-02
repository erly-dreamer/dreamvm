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
        let idx = self.heap.alloc_young(words.len());
        self.heap.young[idx..idx + words.len()].copy_from_slice(words);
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

    pub(crate) fn u64(&mut self, val: u64) -> RawWord {
        if let Ok(signed) = i64::try_from(val)
            && let Some(sm) = RawWord::try_from_i64(signed)
        {
            return sm;
        }
        // A positive single-limb bigint fits in 2 young words (header + limb).
        self.heap.reserve_young(2);
        match self
            .heap
            .with_heap_mut(|h| dreamvm_core_heap::bigint::from_u64(h, val))
        {
            Some((w, None)) => w,
            _ => RawWord::small(0),
        }
    }

    fn charlist(&mut self, text: &str) -> RawWord {
        text.chars().rev().fold(RawWord::nil(), |tail, c| {
            let head = RawWord::small(i64::from(u32::from(c)));
            RawWord::direct(TAG_CONS, SPACE_YOUNG, self.push(&[head, tail]))
        })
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

/// The `Format` lines of the `max_heap_size` report after the process line
/// (`reached_max_heap_size`, `erl_gc.c`).
const MAX_HEAP_FORMAT_REST: &str = "~n     Context:            maximum heap size reached~n     \
Max Heap Size:      ~p~n     Total Heap Size:    ~p~n     Kill:               ~p~n     \
Error Logger:       ~p~n     Message Queue Len:  ~p~n     GC Info:            ~p~n     \
Stacktrace:         ~p~n";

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
        heap.young.len(),
        0,
        heap.young_mature_limit,
        stack_words,
        heap.old_top,
        heap.young_top,
        bin_words(heap.bin_vheap_young),
        bin_words(heap.bin_vheap_limit),
        bin_words(heap.bin_vheap_old),
        bin_words(heap.bin_old_vheap_limit),
    ]
}

/// The `{log, error, Format, Args, Meta}` event OTP logs when `actor` exceeds
/// its `max_heap_size` with `error_logger` set. `node` names the node when it
/// is alive. The stacktrace is reported empty.
pub(crate) fn max_heap_size_report(
    actor: &Actor,
    setting: MaxHeapSize,
    node: Option<RawWord>,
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
            total_words: heap.total_heap_words(),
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
    let fields = [
        small(setting.size as usize),
        small(total),
        flag(setting.kill),
        flag(true),
        small(queue_len),
        info,
        RawWord::nil(),
    ];
    let (process_line, args) = match node {
        Some(node) => (
            "     Process:            ~p on node ~p",
            s.list(&[&[actor.hot.pid, node][..], &fields].concat()),
        ),
        None => (
            "     Process:            ~p ",
            s.list(&[&[actor.hot.pid][..], &fields].concat()),
        ),
    };
    let format = s.charlist(&format!("{process_line}{MAX_HEAP_FORMAT_REST}"));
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
        let time_us = dreamvm_core_heap::clock::system_time_ns() / 1_000;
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

/// Where emulator log events go: the process `erlang:system_flag(system_logger, _)`
/// stored, or the process registered as `logger` for `logger` (the default);
/// `undefined` drops them. A stored process that has exited is replaced by
/// `logger` and the event goes there, as OTP's system message dispatcher does
/// when it finds the stored process gone (`erl_trace.c`).
///
/// A report from `from` that would reach `from` itself through the registered
/// name is dropped, as OTP drops one the `logger` process sent; a configured
/// process gets its own reports.
pub fn system_logger_target(
    code_server: &dreamvm_core_code::CodeServer,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    logger_atom: u32,
    from: Option<RawWord>,
) -> Option<RawWord> {
    use core::sync::atomic::Ordering;
    let configured = code_server.system_logger.load(Ordering::Acquire);
    let setting = RawWord(configured);
    let registered = if setting.as_pid().is_some() {
        if dir.is_alive(setting) {
            return Some(setting);
        }
        let _ = code_server.system_logger.compare_exchange(
            configured,
            RawWord::atom(logger_atom).0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        dir.whereis_name(logger_atom)
    } else {
        match setting.as_atom() {
            _ if configured == 0 => dir.whereis_name(logger_atom),
            Some(name) => dir.whereis_name(name),
            None => None,
        }
    };
    registered.filter(|&pid| Some(pid) != from)
}

/// `erlang:system_info(system_logger)`: the stored setting, `logger` by default.
pub(crate) fn system_logger_setting(
    code_server: Option<&dreamvm_core_code::CodeServer>,
    logger_atom: u32,
) -> RawWord {
    match code_server.map_or(0, |cs| {
        cs.system_logger.load(core::sync::atomic::Ordering::Acquire)
    }) {
        0 => RawWord::atom(logger_atom),
        raw => RawWord(raw),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_core_actor::PidSlotDirectory;
    use dreamvm_core_code::CodeModule;

    use super::*;

    /// The report's `(Format, Args)` as text and an argument count.
    fn format_and_arity(event: &DetachedTerm) -> (String, usize) {
        let mut heap = RegionOwner::with_capacity(512, 0);
        let event = event.materialize_into(&mut heap);
        let list = |heap: &RegionOwner, mut list: RawWord| {
            let mut items = Vec::new();
            while let Some((head, tail)) = heap
                .with_turn_read(list, |read, bw| {
                    let (h, t) = read.as_cons(bw)?;
                    Some((h.raw(), t.raw()))
                })
                .flatten()
            {
                items.push(head);
                list = tail;
            }
            items
        };
        let element = |n| {
            heap.with_turn_read(event, |read, bw| {
                Some(read.tuple_element_1based(bw, n)?.raw())
            })
            .flatten()
            .unwrap()
        };
        let text = list(&heap, element(3))
            .into_iter()
            .map(|c| char::from_u32(c.as_small().unwrap() as u32).unwrap())
            .collect();
        (text, list(&heap, element(4)).len())
    }

    #[test]
    fn max_heap_report_names_the_node_only_when_alive() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let actor = Actor::new_beam(pid, Arc::new(CodeModule::new(1, &[], [], &[], 0)), 64, 0);
        let gl = DetachedTerm::immediate(pid);
        let node = RawWord::atom(atoms.intern("probe@host"));

        let (alive, alive_args) = format_and_arity(&max_heap_size_report(
            &actor,
            MaxHeapSize::DEFAULT,
            Some(node),
            &gl,
            &atoms,
        ));
        assert!(alive.starts_with("     Process:            ~p on node ~p~n     Context:"));
        assert_eq!(alive_args, 9);

        let (local, local_args) = format_and_arity(&max_heap_size_report(
            &actor,
            MaxHeapSize::DEFAULT,
            None,
            &gl,
            &atoms,
        ));
        assert!(local.starts_with("     Process:            ~p ~n     Context:"));
        assert!(local.ends_with("Stacktrace:         ~p~n"));
        assert_eq!(local_args, 8);
    }
}
