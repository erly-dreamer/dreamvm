//! ERTS break-menu state-dump rendering (the `p`/`i`/`l`/`d`/`D`/`k` keys).
//!
//! The SIGINT/break handler (`dreamvm-cli`) runs on the tokio signal task,
//! which does not own the resident store, code server, or ETS registry: those
//! live on the scheduler thread, so the handler cannot snapshot live VM state
//! directly. Instead it sends a
//! [`dreamvm_node_substrate::SubstrateQuery::BreakInfo`] over the existing
//! authoritative-read hatch (the same request/reply primitive `process_info`'s
//! cross-thread `IsProcessAlive` / `Whereis` reads use) and blocks on a
//! one-shot reply. `drain_substrate_queries` calls
//! [`Scheduler::render_break_info`] here, on the scheduler thread, where the
//! live tables are reachable under exclusive `&mut Scheduler` ownership.
//!
//! # Layout and DREAM-native numbers
//!
//! Each renderer emits the `erts/emulator/beam/break.c` layout (labels, field
//! order, section markers) but fills it from DREAM's real live state. The
//! absolute numbers it reports (heap words, code sizes, ETS object counts) are
//! DREAM's own internals and legitimately differ from C BEAM's: DREAM packs
//! terms differently and estimates code size from the IR instruction count.
//! This matches the `statistics(io)` posture: a dump of DREAM's internals is a
//! better answer to "the operator pressed `i`" than a blank screen, and the
//! numbers being DREAM-native is documented rather than papered over.
//!
//! All renderers emit `\n` line endings; the break handler cooks them to
//! `\r\n` for the raw tty (`prim_tty` clears `OPOST`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use dreamvm_node_substrate::{
    BreakInfoEntry, BreakInfoKind, ProcessKillEntry, SystemInfoProcessStats, SystemInfoShared,
};

use crate::Scheduler;

#[cfg(feature = "term-heap-kernel-migration")]
fn render_selected_port_data(
    data: dreamvm_term::OwnedTerm,
    local_node: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Option<String> {
    let term = dreamvm_etf::owned_to_etf(data).ok()?;
    render_selected_port_data_etf(term, local_node, atom_table)
}

#[cfg(any(feature = "term-heap-kernel-migration", test))]
fn render_selected_port_data_etf(
    term: erly_etf::Term,
    local_node: &str,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Option<String> {
    erly_io_lib::format_with_node_channels("~p", &[term], |node| {
        if node == local_node {
            Some(0)
        } else {
            atom_table.existing(node).map(|atom| atom.index())
        }
    })
    .ok()
}

impl Scheduler {
    /// Render the break-menu state dump selected by `kind` from live VM state.
    ///
    /// Called from `drain_substrate_queries` on the scheduler thread in
    /// response to a [`dreamvm_node_substrate::SubstrateQuery::BreakInfo`]. The
    /// returned `String` is shipped back over the query's one-shot reply and
    /// written to the tty by the break handler. See the module docs for the
    /// DREAM-native-numbers posture.
    pub fn render_break_info(&mut self, kind: BreakInfoKind) -> String {
        match kind {
            BreakInfoKind::Loaded => self.render_break_loaded(),
            BreakInfoKind::SystemInfo => self.render_break_system_info(),
            BreakInfoKind::ProcInfo => self.render_break_proc_info(),
            BreakInfoKind::Distribution => self.render_break_distribution(),
            BreakInfoKind::DbTables => self.render_break_db_tables(),
            BreakInfoKind::PortInfo => self.render_break_port_info(),
        }
    }

    /// Collect the loaded-module set the same way `fill_crashdump` does: the
    /// code server's two-version registry, supplemented by the interpreter
    /// dispatch table for modules registered directly (the boot driver / tests)
    /// that never went through `code_server`. Each entry is
    /// `(name, current_size_bytes, old_size_bytes)`.
    ///
    /// Sizes are DREAM-native estimates (`instruction_count * word_size`); the
    /// loader does not retain the raw `.beam` chunk lengths, so an exact C-BEAM
    /// byte count is not available. The relative sizes are meaningful.
    fn module_size_set(&self) -> Vec<(String, u64, Option<u64>)> {
        let mut modules: Vec<(String, u64, Option<u64>)> = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .module_snapshot()
            .into_iter()
            .map(|m| (m.name, m.current_size_bytes.unwrap_or(0), m.old_size_bytes))
            .collect();

        let covered: HashSet<String> = modules.iter().map(|(n, _, _)| n.clone()).collect();
        let observations = self.env.modules.metadata_observations();
        for observation in observations {
            let name = observation.name.as_str().to_owned();
            if !covered.contains(&name) {
                let size = (observation.instruction_count * std::mem::size_of::<usize>()) as u64;
                modules.push((name, size, None));
            }
        }
        modules.sort_by(|a, b| a.0.cmp(&b.0));
        modules
    }

    /// `l` -- loaded modules. OTP `break.c::loaded`: prints the current/old code
    /// totals, then one line per module `"<name> <cur>[ (<old> old)]"`.
    fn render_break_loaded(&self) -> String {
        let modules = self.module_size_set();
        let cur_total: u64 = modules.iter().map(|(_, c, _)| *c).sum();
        let old_total: u64 = modules.iter().filter_map(|(_, _, o)| *o).sum();

        let mut out = String::new();
        // DREAM-native: sizes estimated from the IR instruction count, not the
        // raw .beam chunk length (see module_size_set).
        let _ = writeln!(out, "Current code: {cur_total}");
        let _ = writeln!(out, "Old code: {old_total}");
        for (name, cur, old) in &modules {
            match old {
                Some(o) if *o != 0 => {
                    let _ = writeln!(out, "{name} {cur} ({o} old)");
                }
                _ => {
                    let _ = writeln!(out, "{name} {cur}");
                }
            }
        }
        out
    }

    /// `i` -- system info. OTP `break.c::info` dumps memory areas, atom / module
    /// / export / register / fun tables, the node + dist tables, and every
    /// allocator's internal arenas. Those allocator internals have no DREAM
    /// analogue (DREAM uses Rust's allocator, not the ERTS slab allocators), so
    /// this renders the cross-implementation-meaningful counts DREAM tracks. All
    /// numbers are DREAM-native; the block is labelled as such so an operator is
    /// not misled into comparing them against C BEAM's allocator dump.
    fn render_break_system_info(&self) -> String {
        self.break_system_info_shared()
            .render(self.break_system_info_process_stats())
    }

    /// Snapshot fields backed by the environment shared by every scheduler.
    pub(crate) fn break_system_info_shared(&self) -> SystemInfoShared {
        let atoms = self.env.atom_table.len() as u64;
        let modules = self.module_size_set();
        let module_count = modules.len() as u64;
        let code_words: u64 = modules.iter().map(|(_, c, _)| *c).sum::<u64>() / 8;
        let ets_tables = self.env.resident_ets_registry.table_count() as u64;
        SystemInfoShared::new(atoms, module_count, ets_tables, code_words)
    }

    /// Snapshot the fields owned by this scheduler's resident store.
    pub(crate) fn break_system_info_process_stats(&self) -> SystemInfoProcessStats {
        let stats = self.kernel.resident_memory_stats();
        SystemInfoProcessStats {
            process_count: stats.process_count as u64,
            process_heap_words: stats.total_heap_words as u64,
        }
    }

    /// Render one process in the `break.c::print_process_info` layout. Shared by
    /// the `p` (proc info) and `k` (process killer) dumps. `current_function` is
    /// resolved from the resident Store task (the live program counter), exactly
    /// as `fill_crashdump` does it.
    fn render_one_process(
        &self,
        out: &mut String,
        pid: &dreamvm_term::Pid,
        s: &dreamvm_process::ProcessSnapshot,
    ) {
        let current_function = self
            .kernel
            .with_beam_task(pid, |task| {
                let owner = task.interp.current_dispatch_activated_module()?;
                let module = owner.module();
                let func = module.function_at_ip(task.interp.ip)?;
                let module_name = owner.atom(module.name)?;
                let function_name = owner.atom(func.name)?;
                Some(format!(
                    "{}:{}/{}",
                    module_name.atom().as_str(),
                    function_name.atom().as_str(),
                    func.arity
                ))
            })
            .flatten();

        let _ = writeln!(out, "=proc:{}", s.pid);
        let _ = writeln!(out, "State: {}", s.state);
        if let Some(name) = &s.registered_name {
            let _ = writeln!(out, "Name: {name}");
        }
        if let Some(spawned) = &s.spawned_as {
            let _ = writeln!(out, "Spawned as: {spawned}");
        }
        if let Some(cf) = &current_function {
            let _ = writeln!(out, "Current call: {cf}");
        }
        let _ = writeln!(out, "Message queue length: {}", s.message_queue_len);
        let _ = writeln!(out, "Reductions: {}", s.reductions);
        // DREAM-native: words over young+old heap; DREAM has no separate stack
        // segment (the call stack lives in the interpreter frame), so this is a
        // heap-words count, not C BEAM's stack+heap arena size.
        let _ = writeln!(out, "Stack+heap: {}", s.stack_heap_words);
    }

    /// `p` -- proc info. OTP `break.c::process_info` walks every live process
    /// and prints its `print_process_info` block.
    fn render_break_proc_info(&mut self) -> String {
        let mut out = String::new();
        let mut entries = self.render_break_process_entries();
        entries.sort_by_key(|entry| entry.pid.id());
        for entry in entries {
            out.push_str(&entry.info);
        }
        out
    }

    /// `d` -- distribution info. OTP `dist.c::distribution_info`: prints
    /// `=node:<sysname>`, then `=no_distribution` when the node is not alive
    /// (`nonode@nohost`), else one `info_dist_entry` block per connected dist
    /// node -- `=visible_node:<chan>` / `=hidden_node:<chan>` followed by
    /// `Name: <sysname>` (`dist.c:4871`).
    ///
    /// DREAM reads the connected-peer set from the daemon-pushed pool mirror in
    /// `dreamvm-bif-erlang` (`connected_peers_snapshot`): the same store
    /// `erlang:nodes/{0,1,2}` read from, so the `d` dump and `nodes/0` never
    /// diverge. The scheduler thread cannot reach the daemon-owned `DreamNode`
    /// directly (`dreamvm-node` is a higher layer), but the daemon already
    /// mirrors its connected-node table into that store after every `poll_all`,
    /// so the read needs no round-trip back to the daemon.
    ///
    /// DREAM-native numbers: OTP's channel number after `=visible_node:` is the
    /// dist entry's internal atom-table index (`dist_entry_channel_no`,
    /// `erl_node_container_utils.h:109`) -- an ERTS-internal id with no
    /// cross-implementation meaning. DREAM emits the per-peer `connection_id`
    /// there instead (its own channel analogue, and the more meaningful number).
    /// OTP's `Controller` pid, the referred-node refc dump
    /// (`erts_print_node_info`), and the per-entry monitor / link lists have no
    /// DREAM pool-store analogue, so they are omitted rather than fabricated --
    /// the same posture as the `D` (ETS) and `o` (port) renderers. DREAM's pool
    /// tracks only established peers, so the `=pending` / `=not_connected`
    /// transient dist-entry states OTP can show do not arise here.
    fn render_break_distribution(&self) -> String {
        let node = self.kernel.local_node();
        let mut out = String::new();
        let _ = writeln!(out, "=node:{node}");
        if node.as_str() == "nonode@nohost" {
            let _ = writeln!(out, "=no_distribution");
            return out;
        }
        let peers =
            dreamvm_bif_erlang::lifecycle::connected_peers_snapshot_on(&self.env.vm_registries);
        for (name, conn_id) in &peers.visible {
            let _ = writeln!(out, "=visible_node:{conn_id}");
            let _ = writeln!(out, "Name: {name}");
        }
        for (name, conn_id) in &peers.hidden {
            let _ = writeln!(out, "=hidden_node:{conn_id}");
            let _ = writeln!(out, "Name: {name}");
        }
        out
    }

    /// `D` -- ETS tables. OTP `break.c`/`erl_db.c::db_info`: prints one block
    /// per table -- `=ets:<owner>`, then Table / Name / Objects / Type.
    ///
    /// DREAM-native: `Words` (table memory) is not tracked in the ETS snapshot,
    /// so it is omitted rather than fabricated; the object count and type are
    /// accurate.
    fn render_break_db_tables(&self) -> String {
        self.render_break_db_table_entries()
            .into_iter()
            .map(|entry| entry.info)
            .collect()
    }

    /// Snapshot the shared ETS registry once for a node-wide `D` query.
    pub(crate) fn render_break_db_table_entries(&self) -> Vec<BreakInfoEntry> {
        let tables = match self.env.resident_ets_registry.snapshot_host_table_infos() {
            Ok(tables) => tables,
            Err(reason) => {
                return vec![BreakInfoEntry {
                    sort_key: 0,
                    info: format!("=ets:snapshot_unavailable\nReason: {reason:?}\n"),
                }];
            }
        };
        tables
            .into_iter()
            .enumerate()
            .map(|(position, table)| {
                let mut info = String::new();
                let _ = writeln!(info, "=ets:{}", table.owner);
                let _ = writeln!(info, "Table: {}", table.name);
                let _ = writeln!(info, "Name: {}", table.name);
                let _ = writeln!(info, "Objects: {}", table.object_count);
                let _ = writeln!(
                    info,
                    "Type: {}",
                    match table.table_type {
                        dreamvm_ets::TableType::Set => "set",
                        dreamvm_ets::TableType::OrderedSet => "ordered_set",
                        dreamvm_ets::TableType::Bag => "bag",
                        dreamvm_ets::TableType::DuplicateBag => "duplicate_bag",
                    }
                );
                BreakInfoEntry {
                    sort_key: position as u64,
                    info,
                }
            })
            .collect()
    }

    /// `k` -- process killer listing for the interactive sub-loop.
    ///
    /// OTP `break.c::process_killer` walks the process table newest-first
    /// (`for (i = max-1; i >= 0; i--)`) and, per process, prints its
    /// `print_process_info` block, the `(k)ill (n)ext (r)eturn:` prompt, and
    /// reads a key: `k` sends a `kill` exit signal, `n` advances, anything else
    /// returns to the shell.
    ///
    /// DREAM cannot run that interactive read on the scheduler thread: the
    /// keystrokes arrive on the SIGINT/break-handler thread, not the scheduler
    /// thread. So the scheduler contributes one [`ProcessKillEntry`] per owned
    /// process here,
    /// carrying the resolved pid and its pre-rendered info block. The node-wide
    /// query aggregate orders the records before the break handler drives the
    /// navigation over the tty and routes a `k` back through
    /// [`dreamvm_node_substrate::SubstrateQuery::KillProcess`].
    pub(crate) fn render_break_process_entries(&mut self) -> Vec<ProcessKillEntry> {
        let (pids, process_snapshots) = self.kernel.with_resident_ops(|residents| {
            let pids: HashMap<String, dreamvm_term::Pid> = residents
                .resident_pids()
                .into_iter()
                .filter_map(|pid| {
                    residents
                        .resident_pid(&pid)
                        .map(|resident| (format!("{pid}"), resident))
                })
                .collect();
            (pids, residents.process_snapshots())
        });
        process_snapshots
            .into_iter()
            .filter_map(|snapshot| {
                let pid = pids.get(&snapshot.pid)?.clone();
                let mut info = String::new();
                self.render_one_process(&mut info, &pid, &snapshot);
                Some(ProcessKillEntry { pid, info })
            })
            .collect()
    }

    /// Deliver a `kill` exit signal to `pid` (the `k` sub-loop's kill action).
    ///
    /// OTP `break.c::process_killer`'s `k` case sends a `kill` exit signal from
    /// the init process (`erts_proc_sig_send_exit(.., am_kill, ..)`). `kill` is
    /// the untrappable reason: the target dies with reason `killed` regardless
    /// of `trap_exit`. Returns `true` if the target was alive (signal
    /// delivered), `false` for an already-dead pid -- so the break handler can
    /// confirm the kill before advancing.
    ///
    /// A BEAM resident receives the same queued `Signal::Exit` plus wake as
    /// `apply_host_op`'s `HostOp::Exit` arm. Non-BEAM residents do not enter
    /// the BEAM run lane, so they use the scheduler's complete immediate
    /// teardown transaction instead. Both paths pin the reason to
    /// [`ExitReason::Kill`]. Only local pids are killable from the break menu
    /// (the process list is this node's live table); a non-local pid is a
    /// no-op.
    pub(crate) fn kill_process_from_break(&mut self, pid: &dreamvm_term::Pid) -> bool {
        use dreamvm_process::ExitReason;
        use dreamvm_process::signal_queue::Signal;
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return false;
        }
        if !self.kernel.resident_is_alive(pid) {
            return false;
        }
        match self.kernel.resident_execution_kind(pid) {
            Some(crate::resident_store::ResidentExecutionKind::Beam) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let pushed = self.kernel.with_resident_mut(pid, |process| {
                        process.push_signal(Signal::Exit {
                            from: pid.clone(),
                            reason: ExitReason::Kill,
                            link_exit: false,
                            normal_kills: false,
                            trace_token: None,
                            priority: false,
                        });
                    });
                    if pushed.is_some() {
                        self.kernel.queue_wakeup(pid.clone());
                        return true;
                    }
                    false
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    self.kernel
                        .with_rescheduled_resident_mut(pid, |process| {
                            process.push_signal(Signal::Exit {
                                from: pid.clone(),
                                origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                                reason: ExitReason::Kill,
                                link_exit: false,
                                normal_kills: false,
                                trace_token: None,
                                priority: false,
                            });
                            process.status = dreamvm_process::ProcessStatus::Runnable;
                        })
                        .is_some()
                }
            }
            Some(
                crate::resident_store::ResidentExecutionKind::PendingSpawn
                | crate::resident_store::ResidentExecutionKind::Taskless
                | crate::resident_store::ResidentExecutionKind::RustHost
                | crate::resident_store::ResidentExecutionKind::Fiber,
            ) => {
                self.terminate_process_immediately(pid, ExitReason::Kill);
                true
            }
            None => false,
        }
    }

    /// `o` -- port info. A hidden break key (`do_break` accepts it but the menu
    /// helpstring does not list it): OTP `break.c::port_info` walks the port
    /// table and prints one `print_port_info` block per live port
    /// (`io.c:5134`). DREAM renders the same `=port:` per-port blocks from the
    /// scheduler's live `PortTable`.
    ///
    /// DREAM-native subset of OTP's `print_port_info` layout: the fields
    /// DREAM's port table actually holds (`=port:<id>`, `Connected`, the owner
    /// pid, the driver / program name, `OS pid`, `Input` / `Output` byte counts,
    /// and the opaque `Port Data` slot when set). OTP's per-port state-flag
    /// dump, task flags, slot index, links/monitors, suspended list, and
    /// output-queue size have no DREAM analogue (DREAM has no ERTS port
    /// state-flag word, no `erl_ioq`, and the port table holds no link/monitor
    /// sets; those live on the owning process), so they are omitted rather than
    /// fabricated, the same posture as the `D` (ETS) and `d` (distribution)
    /// renderers.
    ///
    /// `ram_file` / IP-tracer ports (which live in separate backing maps with
    /// no spawn-`Port` record) render just the `=port:` marker + any port data:
    /// the port table exposes no owner/byte accessor for them, and emitting the
    /// marker keeps the enumeration complete (every live port is listed).
    fn render_break_port_info(&self) -> String {
        self.render_break_port_entries()
            .into_iter()
            .map(|entry| entry.info)
            .collect()
    }

    /// Render the records owned by this scheduler's port table.
    pub(crate) fn render_break_port_entries(&self) -> Vec<BreakInfoEntry> {
        let table = &self.io.port_table;
        #[cfg(feature = "term-heap-kernel-migration")]
        let local_node = self.kernel.local_node();
        let mut entries = Vec::new();
        for id in table.port_ids() {
            let mut info = String::new();
            let _ = writeln!(info, "=port:{id}");
            if let Ok(Some(port)) = table.get(&id) {
                let _ = writeln!(info, "Connected: {}", port.owner_pid);
                if let Some(os_pid) = port.os_pid {
                    let _ = writeln!(info, "OS pid: {os_pid}");
                }
                // OTP renders `Port controls external process: <name>` for a
                // spawn port (`io.c:5178`). DREAM's spawn/fd ports carry the
                // program / command string in `Port::name`.
                if !port.name.is_empty() {
                    let _ = writeln!(info, "Port controls external process: {}", port.name);
                }
                let _ = writeln!(
                    info,
                    "Input: {}",
                    port.bytes_in.load(std::sync::atomic::Ordering::Relaxed)
                );
                let _ = writeln!(
                    info,
                    "Output: {}",
                    port.bytes_out.load(std::sync::atomic::Ordering::Relaxed)
                );
            }
            // The opaque `port_set_data/2` slot (`Port Data: %T`, `io.c:5192`).
            // OTP only prints the line after a value has replaced the initial
            // `undefined`. The selected table returns its immutable owner and
            // formats its semantic ETF projection directly, without rebuilding
            // a legacy `Term` or exposing a Fragment root.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Ok(Some(data)) = table.get_port_data(&id)
                && !matches!(data.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "undefined")
            {
                let _ = writeln!(info, "Port Data: {data}");
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Ok(Some(dreamvm_port::SelectedPortDataSnapshot::Value(data))) =
                table.get_port_data_owned(&id)
                && let Some(rendered) =
                    render_selected_port_data(data, local_node.as_str(), self.atom_table())
            {
                let _ = writeln!(info, "Port Data: {rendered}");
            }
            entries.push(BreakInfoEntry {
                sort_key: id.id(),
                info,
            });
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::render_selected_port_data_etf;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_node_substrate::BreakInfoKind;

    use crate::Scheduler;

    /// A fresh scheduler is never empty: the `application_controller`
    /// placeholder process is registered, so the state-dump renderers always
    /// have at least one process and the live tables to walk. These tests prove
    /// the seam returns real OTP-layout text rather than the blank screen the
    /// break menu would otherwise show.
    fn scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    /// `l` -- loaded modules. OTP `break.c::loaded` opens with the two code
    /// totals. The numbers are DREAM-native, but the labels and structure are
    /// the OTP contract.
    #[test]
    fn loaded_renders_otp_code_totals_header() {
        let out = scheduler().render_break_info(BreakInfoKind::Loaded);
        assert!(
            out.contains("Current code:") && out.contains("Old code:"),
            "loaded dump missing OTP code-total header:\n{out}"
        );
    }

    /// `i` -- system info. Must surface DREAM's real atom/process counts under
    /// the DREAM-native banner, never an empty render.
    #[test]
    fn system_info_renders_live_counts() {
        let out = scheduler().render_break_info(BreakInfoKind::SystemInfo);
        assert!(
            out.contains("DREAM-native"),
            "missing native banner:\n{out}"
        );
        assert!(out.contains("Atoms:"), "missing Atoms line:\n{out}");
        assert!(out.contains("Processes:"), "missing Processes line:\n{out}");
    }

    /// `p` -- proc info. The AC placeholder guarantees at least one `=proc:`
    /// block with the OTP field labels.
    #[test]
    fn proc_info_renders_at_least_one_process_block() {
        let out = scheduler().render_break_info(BreakInfoKind::ProcInfo);
        assert!(out.contains("=proc:"), "no =proc: block:\n{out}");
        assert!(out.contains("State:"), "no State: field:\n{out}");
        assert!(
            out.contains("Reductions:") && out.contains("Stack+heap:"),
            "missing OTP proc fields:\n{out}"
        );
    }

    /// `d` -- distribution. A non-distributed node renders `=node:nonode@nohost`
    /// then `=no_distribution`, matching `dist.c::distribution_info`.
    #[test]
    fn distribution_renders_no_distribution_for_local_node() {
        let out = scheduler().render_break_info(BreakInfoKind::Distribution);
        assert!(
            out.contains("=node:nonode@nohost"),
            "missing local node line:\n{out}"
        );
        assert!(
            out.contains("=no_distribution"),
            "non-distributed node must report =no_distribution:\n{out}"
        );
    }

    /// `d` -- distribution, connected peers. A distributed node (non-`nonode`
    /// local name) with peers in the pool renders one `info_dist_entry`-shaped
    /// block per peer: `=visible_node:<conn_id>` / `=hidden_node:<conn_id>`
    /// followed by `Name: <peer>`, matching `dist.c::distribution_info`. The
    /// peer set is read from the same `dreamvm-bif-erlang` pool store `nodes/0`
    /// uses, so this proves the layer-clean read hatch is wired end to end.
    #[test]
    fn distribution_renders_connected_peer_entries() {
        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let token = sched
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse("dream@host").expect("valid node name"),
            0,
        )
        .expect("reserve wire identity");
        sched
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate distribution");
        // Seed the daemon-pushed pool mirror into THIS scheduler's per-VM
        // registries (the break render reads via `connected_peers_snapshot_on`,
        // not the process-wide fallback), so the write and the read see the
        // same store.
        dreamvm_bif_erlang::lifecycle::update_node_pool_on(
            &sched.vm_registries(),
            vec![("visible@host".to_owned(), 7, 11)],
            vec![("hidden@host".to_owned(), 42, 12)],
        );
        let out = sched.render_break_info(BreakInfoKind::Distribution);

        // Local node line, and NOT the non-distributed verdict.
        assert!(
            out.contains("=node:dream@host"),
            "missing distributed local node line:\n{out}"
        );
        assert!(
            !out.contains("=no_distribution"),
            "a distributed node must not report =no_distribution:\n{out}"
        );
        // Visible peer block: OTP marker + connection_id (the DREAM channel
        // analogue) + the Name line.
        assert!(
            out.contains("=visible_node:7"),
            "missing visible-node block with connection_id:\n{out}"
        );
        assert!(
            out.contains("Name: visible@host"),
            "visible-node block must carry the peer Name:\n{out}"
        );
        // Hidden peer block.
        assert!(
            out.contains("=hidden_node:42"),
            "missing hidden-node block with connection_id:\n{out}"
        );
        assert!(
            out.contains("Name: hidden@host"),
            "hidden-node block must carry the peer Name:\n{out}"
        );

        // Clean up this scheduler's pool so it does not leak (other tests in
        // this binary that share the thread-local fallback are unaffected
        // because the seed above targeted `sched`'s own registries).
        dreamvm_bif_erlang::lifecycle::update_node_pool_on(&sched.vm_registries(), vec![], vec![]);
    }

    /// `D` -- ETS tables. A fresh node may have boot tables; the renderer must
    /// not panic and any block it emits carries the OTP `=ets:` marker. (We do
    /// not assert a specific table exists -- that depends on boot state -- only
    /// that the renderer runs and is well-formed.)
    #[test]
    fn db_tables_renders_without_panic() {
        let out = scheduler().render_break_info(BreakInfoKind::DbTables);
        for line in out.lines().filter(|l| l.starts_with("=")) {
            assert!(line.starts_with("=ets:"), "stray section marker: {line}");
        }
    }

    /// The process-list contribution carries the typed pid beside its OTP
    /// `print_process_info` block. Node-wide query aggregation supplies the
    /// final ordering.
    #[test]
    fn process_entries_carry_their_rendered_pid_blocks() {
        use dreamvm_process::SpawnOpts;

        let mut sched = scheduler();
        let named = sched.test_admit_resident(SpawnOpts::default());
        let name = sched
            .atom_table()
            .intern("break_named_taskless")
            .expect("test atom fits");
        sched
            .test_with_resident_ops(|residents| residents.register_name(name, named.clone()))
            .expect("taskless process accepts a registered name");
        let entries = sched.render_break_process_entries();
        assert!(
            !entries.is_empty(),
            "killer listing must not be empty (AC placeholder is always live)"
        );
        for e in &entries {
            assert!(
                e.info.contains("=proc:") && e.info.contains("State:"),
                "each entry carries its OTP print_process_info block:\n{}",
                e.info
            );
            assert!(
                e.info.contains(&format!("=proc:{}", e.pid)),
                "the info block's pid must match the entry pid {}:\n{}",
                e.pid,
                e.info
            );
        }
        let named = entries
            .iter()
            .find(|entry| entry.pid == named)
            .expect("the named taskless resident is captured");
        assert!(named.info.contains("Name: break_named_taskless\n"));
        assert!(
            !named.info.contains("Current call:"),
            "a taskless resident retains the absent current-function fallback"
        );
    }

    /// `k` sub-loop kill action for a BEAM resident. Killing a live local
    /// process reports `true` and queues an untrappable `kill` exit signal
    /// (reason [`ExitReason::Kill`]) plus a wakeup, exactly as OTP `break.c`'s
    /// `k` case sends `am_kill` from init. A pid not in the live table reports
    /// `false` (no signal to send).
    #[test]
    fn kill_process_from_break_queues_an_untrappable_kill() {
        use std::sync::Arc;

        use dreamvm_ir::lower;
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_process::{ExitReason, SpawnOpts};
        use dreamvm_term::Term;

        use crate::EntryPoint;

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_balanced"))
                .expect("parse BEAM fixture");
        let module = lower(&repr, &bif_table).expect("lower BEAM fixture");
        let mut sched = Scheduler::new(atom_table, bif_table);
        let module = sched
            .activate_portable_module(Arc::new(module))
            .expect("activate BEAM fixture");
        let function = sched.atom_table().intern("spin").expect("test atom fits");
        let victim = sched.spawn_activated_module(
            module,
            EntryPoint {
                function,
                args: vec![Term::int(1_000)],
            },
            SpawnOpts::default(),
        );
        let victim_pid = victim.clone();
        assert!(
            sched.test_with_resident_ops(|residents| residents.is_alive(&victim)),
            "victim must start alive"
        );

        assert!(
            sched.kill_process_from_break(&victim_pid),
            "killing a live local process must report the signal was delivered"
        );
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            sched.test_pending_wakeup_nominations(),
            vec![victim_pid.clone()],
            "the BEAM signal path nominates the exact target for a wake"
        );
        // The queued signal is an untrappable Kill from the break menu.
        let sig = sched
            .test_with_resident_mut_preserving_membership(&victim, |process| process.next_signal())
            .flatten()
            .expect("a kill Exit signal must be queued");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    link_exit: false,
                    ..
                }
            ),
            "break kill must queue an untrappable Kill exit signal; got {sig:?}"
        );

        // A pid that is not in the live table cannot be killed.
        let ghost = sched
            .vm_identity_domain()
            .mint_pid(999_999, 0)
            .expect("valid absent local pid");
        assert!(
            !sched.kill_process_from_break(&ghost),
            "killing a pid absent from the live table must report false"
        );
    }

    /// Non-BEAM residents never enter the BEAM run lane. The break kill
    /// therefore commits the scheduler's existing complete teardown
    /// transaction instead of leaving an exit signal on a resident that cannot
    /// consume it.
    #[test]
    fn kill_process_from_break_closes_a_non_run_lane_resident() {
        use dreamvm_process::SpawnOpts;

        let mut sched = scheduler();
        let victim = sched.test_admit_resident(SpawnOpts::default());
        assert!(
            sched.kill_process_from_break(&victim),
            "killing a live taskless resident reports success"
        );
        assert!(
            !sched.test_contains_resident(&victim),
            "the immediate teardown transaction removes the taskless resident"
        );
    }

    /// `o` -- port info (hidden key). A fresh node has no ports, so the render
    /// is empty (matching OTP `port_info`, which walks the table and prints
    /// nothing when it is empty). The renderer must not panic and must emit no
    /// stray section markers.
    #[test]
    fn port_info_empty_when_no_ports() {
        let out = scheduler().render_break_info(BreakInfoKind::PortInfo);
        assert!(
            out.lines().all(|l| l.starts_with("=port:")
                || l.starts_with("Connected:")
                || l.starts_with("OS pid:")
                || l.starts_with("Port controls")
                || l.starts_with("Input:")
                || l.starts_with("Output:")
                || l.starts_with("Port Data:")),
            "port info render has unexpected lines:\n{out}"
        );
        // A fresh scheduler (no ports opened) renders nothing.
        assert!(
            out.is_empty(),
            "a node with no open ports must render an empty port dump:\n{out}"
        );
    }

    /// `o` -- port info with a live spawn port. Opening a real `{spawn_executable,
    /// /bin/cat}` port must produce an OTP-layout `=port:` block carrying the
    /// live fields DREAM's port table holds: the `Connected` owner pid, the
    /// program name, and the `Input` / `Output` byte counters. This is the point
    /// of the `o` key: a per-port dump of live data, not a blank screen.
    #[test]
    fn port_info_renders_per_port_block_for_live_spawn_port() {
        use dreamvm_port::PortConfig;

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let _guard = rt.enter();
        let mut sched = scheduler();
        // A fresh owner pid on the local node.
        let owner = sched
            .vm_identity_domain()
            .mint_pid(7, 0)
            .expect("valid local port owner");
        let config = PortConfig {
            name: "/bin/cat".to_string(),
            program: "/bin/cat".to_string(),
            ..Default::default()
        };
        let port_id = sched
            .port_table_mut()
            .open_port(&config, owner, rt.handle())
            .expect("open /bin/cat spawn port");

        let out = sched.render_break_info(BreakInfoKind::PortInfo);
        assert!(
            out.contains(&format!("=port:{port_id}")),
            "per-port block missing the =port: marker:\n{out}"
        );
        assert!(
            out.contains("Connected:"),
            "per-port block must name the connected owner pid:\n{out}"
        );
        assert!(
            out.contains("Port controls external process: /bin/cat"),
            "per-port block must name the program:\n{out}"
        );
        assert!(
            out.contains("Input:") && out.contains("Output:"),
            "per-port block must carry the Input/Output byte counters:\n{out}"
        );

        // Close the port so the reader task tears down cleanly.
        let _ = sched.port_table_mut().remove_port(&port_id);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn port_info_formats_selected_owned_data_without_rebuilding_a_term() {
        let mut sched = scheduler();
        let owner = sched
            .vm_identity_domain()
            .mint_pid(7, 0)
            .expect("valid local port owner");
        let port = sched
            .port_table_mut()
            .register_ram_file(true, owner)
            .expect("register selected RAM-file port");
        let update = sched
            .port_table_mut()
            .set_port_data_owned(
                &port,
                dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("opaque_data")),
            )
            .expect("local port identity");
        match update {
            dreamvm_port::SelectedPortDataSet::Stored(update) => update
                .retire()
                .expect("the first selected data write displaces no owner"),
            dreamvm_port::SelectedPortDataSet::Missing(_) => {
                panic!("the registered RAM-file port remains live")
            }
        }

        let out = sched.render_break_info(BreakInfoKind::PortInfo);
        assert!(out.contains(&format!("=port:{port}")));
        assert!(out.contains("Port Data: opaque_data"));
    }

    #[test]
    fn selected_port_data_formatter_matches_the_prior_stopped_identity_output() {
        let sched = scheduler();
        let domain = sched.vm_identity_domain();
        let pid = domain.mint_pid(7, 0).expect("valid local pid");
        let port = domain.mint_port(8).expect("valid local port");
        let reference = domain.mint_ref([9, 10, 11]).expect("valid local reference");
        let expected = dreamvm_term::Term::tuple(vec![
            dreamvm_term::Term::pid(pid.clone()),
            dreamvm_term::Term::port(port.clone()),
            dreamvm_term::Term::reference(reference.clone()),
        ])
        .to_string();
        let term = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Pid(pid.to_erly()),
            erly_etf::Term::Port(port.to_erly()),
            erly_etf::Term::Reference(reference.to_erly()),
        ]);

        assert_eq!(
            render_selected_port_data_etf(
                term,
                domain.wire_identity().node().as_atom().as_str(),
                sched.atom_table(),
            )
            .as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn selected_port_data_formatter_uses_remote_atom_channel_at_any_depth() {
        let sched = scheduler();
        let wire_identity = sched.vm_identity_domain().wire_identity();
        let local_node = wire_identity.node();
        let remote = sched.atom_table().intern("remote@host").unwrap();
        let reference = erly_symbols::Ref::new(remote.atom().clone(), 0, &[9, 10, 11]).unwrap();
        let term = erly_etf::Term::Tuple(vec![erly_etf::Term::Tuple(vec![
            erly_etf::Term::Reference(reference),
        ])]);

        let expected = format!("{{{{#Ref<{}.11.10.9>}}}}", remote.index());
        assert_eq!(
            render_selected_port_data_etf(term, local_node.as_atom().as_str(), sched.atom_table(),)
                .as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn selected_port_data_formatter_omits_only_the_unadmitted_value() {
        let sched = scheduler();
        let wire_identity = sched.vm_identity_domain().wire_identity();
        let local_node = wire_identity.node();
        let reference =
            erly_symbols::Ref::new(erly_symbols::Atom::known("missing@host"), 0, &[1]).unwrap();

        assert_eq!(
            render_selected_port_data_etf(
                erly_etf::Term::Reference(reference),
                local_node.as_atom().as_str(),
                sched.atom_table(),
            ),
            None,
        );
        assert_eq!(
            render_selected_port_data_etf(
                erly_etf::Term::Atom(erly_symbols::Atom::known("next_port_data")),
                local_node.as_atom().as_str(),
                sched.atom_table(),
            )
            .as_deref(),
            Some("next_port_data"),
            "one omitted data line must not poison later port entries",
        );
    }
}
