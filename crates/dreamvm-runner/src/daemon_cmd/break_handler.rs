//! The ERTS break handler: SIGINT raises the `BREAK:` menu
//! (`erts/emulator/beam/break.c::do_break`, `sys/unix/sys.c`).
//!
//! The first SIGINT requests a break; a second one while the break is
//! pending exits the emulator, as `sys.c::break_requested` does. The menu
//! runs on its own thread with the terminal back in the mode it had when the
//! emulator started (`erts_do_break_handling`), so keys arrive as a line, the
//! way `sys_get_key` reads them. While the menu owns standard input the BEAM
//! tty reader is paused, which stands in for OTP blocking every scheduler.
//!
//! `+Bi` ignores SIGINT, SIGQUIT and SIGTSTP (`erts_set_ignore_break`), `+Bd`
//! and `+B` install no break handler, and `+Bc` disables the terminal's
//! interrupt character so Ctrl-C reaches the shell (`erts_replace_intr`).

use std::fmt::Write as _;
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory, SignalEnvelope};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_host_runtime::config::BreakMode;
use dreamvm_resources::os_signal::{Disposition, OsSignal, OsSignalOwner, SignalTrap};
use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios};

const HELP: &str = "BREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo\n       (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution\n";

/// What the break menu reads about the running VM.
pub(crate) struct BreakVm {
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) code: dreamvm_core_exec::CodeServerView,
    #[cfg(feature = "ets")]
    pub(crate) ets: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    #[cfg(feature = "ports")]
    pub(crate) ports: Arc<dreamvm_bif_io::core_port_host::CorePortHost>,
}

struct BreakState {
    vm: BreakVm,
    /// The terminal mode at emulator start (`erl_sys_initial_tty_mode`).
    initial_tty: Option<Termios>,
    requested: AtomicBool,
    wake: (Mutex<bool>, Condvar),
}

/// Applies the `+B` mode and, unless it disables the handler, traps SIGINT
/// for the break menu. Returns the trap, which must live as long as the VM.
pub(super) fn install(
    owner: &OsSignalOwner,
    mode: Option<BreakMode>,
    vm: BreakVm,
) -> Option<SignalTrap> {
    let stdin = rustix::stdio::stdin();
    let initial_tty = termios::tcgetattr(stdin).ok();
    match mode {
        // `+Bi`: erts_set_ignore_break.
        Some(BreakMode::Ignore) => {
            for signal in [OsSignal::Int, OsSignal::Quit, OsSignal::Tstp] {
                match owner.set_disposition(signal, Disposition::Ignore) {
                    Ok(()) | Err(dreamvm_resources::os_signal::SetError::Unsupported(_)) => {}
                    Err(error) => {
                        tracing::warn!("cannot ignore {}: {error}", signal.name());
                    }
                }
            }
            return None;
        }
        // `+Bd`: no break handler, and so no SIGQUIT handler either.
        Some(BreakMode::Default) => {
            match owner.set_disposition(OsSignal::Quit, Disposition::Default) {
                Ok(()) | Err(dreamvm_resources::os_signal::SetError::Unsupported(_)) => {}
                Err(error) => {
                    tracing::warn!(
                        "cannot restore the default {} action: {error}",
                        OsSignal::Quit.name()
                    );
                }
            }
            return None;
        }
        // `+Bc`: erts_replace_intr, after the handler below is installed.
        Some(BreakMode::Cooperative) => {
            if let Some(mut mode) = initial_tty.clone() {
                mode.special_codes[SpecialCodeIndex::VINTR] = 0;
                let _ = termios::tcsetattr(stdin, OptionalActions::Now, &mode);
            }
        }
        None => {}
    }

    let state = Arc::new(BreakState {
        vm,
        initial_tty,
        requested: AtomicBool::new(false),
        wake: (Mutex::new(false), Condvar::new()),
    });
    let runner = Arc::clone(&state);
    if let Err(error) = std::thread::Builder::new()
        .name("dream-break".to_owned())
        .spawn(move || break_thread(&runner))
    {
        // A missing break handler is a degraded mode, not a startup abort:
        // report it so it is not mistaken for an intentional `+B` disablement.
        tracing::warn!("break handler thread could not start: {error}");
        return None;
    }
    match owner.trap(OsSignal::Int, move |_, _| {
        // sys.c::break_requested: a second request exits at once.
        if state.requested.swap(true, Ordering::AcqRel) {
            exit(ERTS_INTR_EXIT_STATUS);
        }
        let (pending, wake) = &state.wake;
        *pending.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_one();
    }) {
        Ok(trap) => Some(trap),
        Err(error) => {
            tracing::warn!("SIGINT break trap not available: {error}");
            None
        }
    }
}

/// `erts_exit(ERTS_INTR_EXIT, "")` exits with status 0 (`erl_init.c`).
const ERTS_INTR_EXIT_STATUS: i32 = 0;

fn exit(code: i32) -> ! {
    dreamvm_bif_stdlib::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(code)
}

fn break_thread(state: &BreakState) {
    loop {
        {
            let (pending, wake) = &state.wake;
            let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
            while !*pending {
                pending = wake.wait(pending).unwrap_or_else(PoisonError::into_inner);
            }
            *pending = false;
        }
        dreamvm_bif_stdlib::prim_tty::set_break_active(true);
        let stdin = rustix::stdio::stdin();
        let saved = state.initial_tty.as_ref().and_then(|initial| {
            let current = termios::tcgetattr(stdin).ok()?;
            termios::tcsetattr(stdin, OptionalActions::Now, initial).ok()?;
            Some(current)
        });
        do_break(state);
        state.requested.store(false, Ordering::Release);
        if let Some(saved) = saved {
            let _ = termios::tcsetattr(stdin, OptionalActions::Now, &saved);
        }
        dreamvm_bif_stdlib::prim_tty::set_break_active(false);
    }
}

/// Writes `text` to stdout as `erts_printf` does: a newline becomes CR LF on
/// a terminal.
fn print(text: &str) {
    let stdout = rustix::stdio::stdout();
    let bytes = if termios::isatty(stdout) {
        text.replace('\n', "\r\n").into_bytes()
    } else {
        text.as_bytes().to_vec()
    };
    write_all(stdout, &bytes);
}

fn write_all(fd: BorrowedFd<'_>, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => return,
            Ok(n) => bytes = &bytes[n..],
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(_) => return,
        }
    }
}

/// `sys_get_key(0)`: the first byte of one read, or `None` at end of input.
fn get_key() -> Option<u8> {
    let stdin = rustix::stdio::stdin();
    let mut buf = [0u8; 64];
    loop {
        let mut fds = [rustix::event::PollFd::new(
            &stdin,
            rustix::event::PollFlags::IN | rustix::event::PollFlags::HUP,
        )];
        match rustix::event::poll(&mut fds, None) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
        match rustix::io::read(stdin, &mut buf) {
            Ok(0) => return None,
            Ok(_) => return Some(buf[0]),
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
}

fn do_break(state: &BreakState) {
    let tty = termios::isatty(rustix::stdio::stdin()) && termios::isatty(rustix::stdio::stdout());
    let clearscreen = if tty { "\x1b[J" } else { "" };
    print(&format!("\n{clearscreen}{HELP}"));
    loop {
        let Some(key) = get_key() else {
            exit(0);
        };
        match key {
            b'q' | b'a' | b'*' => exit(0),
            b'A' => {
                print("Crash dump requested by user\n");
                crate::daemon_cmd::write_crashdump_now(
                    "Crash dump requested by user",
                    None,
                    None,
                    dreamvm_host_runtime::config::CrashdumpFormat::Text,
                );
                // ERTS_ERROR_EXIT: the crash dump, then abort().
                dreamvm_bif_stdlib::prim_tty::force_restore_tty();
                dreamvm_resources::process_exit::abort();
            }
            b'c' | b'm' => return,
            b'p' => {
                for pid in live_pids(&state.vm) {
                    print(&process_info(&state.vm, pid));
                }
                return;
            }
            b'o' => {
                print(&port_info(&state.vm));
                return;
            }
            b'D' => {
                print(&db_info(&state.vm));
                return;
            }
            b'i' => {
                print(&info(&state.vm));
                return;
            }
            b'l' => {
                print(&loaded(&state.vm));
                return;
            }
            b'v' => {
                print(&format!(
                    "Erlang (BEAM) emulator version {}\n",
                    dreamvm_host_runtime::config::PINNED_ERTS_VERSION
                ));
                return;
            }
            b'd' => {
                print(&distribution_info(&state.vm));
                return;
            }
            b'k' => {
                process_killer(&state.vm);
                return;
            }
            b'\n' => {}
            other => print(&format!(
                "Invalid option '{}'. Please enter one of the following:\n{HELP}",
                char::from(other)
            )),
        }
    }
}

fn live_pids(vm: &BreakVm) -> Vec<RawWord> {
    let mut pids = vm.dir.all_live_pids();
    pids.sort_by_key(|pid| pid_pair(*pid));
    pids
}

/// `(Number, Serial)` as `erlang:pid_to_list/1` renders a local pid.
fn pid_pair(pid: RawWord) -> (u32, u32) {
    pid.local_pid_numbers().unwrap_or((0, 0))
}

fn pid_text(pid: RawWord) -> String {
    let (number, serial) = pid_pair(pid);
    format!("<0.{number}.{serial}>")
}

/// An atom as `%T` prints it.
fn atom_text(vm: &BreakVm, atom: u32) -> String {
    let name = vm.atoms.resolve(atom).unwrap_or_default();
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
        && !name.contains('@');
    if plain { name } else { format!("'{name}'") }
}

/// `break.c::print_process_info`, with the fields the directory records.
fn process_info(vm: &BreakVm, pid: RawWord) -> String {
    let mut out = format!("=proc:{}\nState: Waiting\n", pid_text(pid));
    if let Some(name) = vm.dir.registered_name_of(pid) {
        let _ = writeln!(out, "Name: {}", atom_text(vm, name));
    }
    if let Some(slot) = vm.dir.slot_for_pid(pid) {
        let packed = slot.cur_mfa_packed.load(Ordering::Acquire);
        if packed != 0 {
            let arity = (packed >> 48) & 0xFF;
            let module = ((packed >> 24) & 0xFF_FFFF) as u32;
            let function = (packed & 0xFF_FFFF) as u32;
            let _ = writeln!(
                out,
                "Current call: {}:{}/{arity}",
                atom_text(vm, module),
                atom_text(vm, function)
            );
        }
        let _ = writeln!(
            out,
            "Message queue length: {}",
            slot.msg_queue_len.load(Ordering::Acquire)
        );
        let _ = writeln!(
            out,
            "Stack+heap: {}",
            slot.total_heap_words.load(Ordering::Acquire)
        );
    }
    out
}

/// `break.c::process_killer`: descending pid order (highest `(number, serial)`
/// first, as break.c's descending process-table walk lands), one key per
/// process.
fn process_killer(vm: &BreakVm) {
    print("\n\nProcess Information\n\n--------------------------------------------------\n");
    let mut pids = live_pids(vm);
    pids.reverse();
    for pid in pids {
        if !vm.dir.is_alive(pid) {
            continue;
        }
        print(&process_info(vm, pid));
        print("(k)ill (n)ext (r)eturn:\n");
        match get_key() {
            None => exit(0),
            Some(b'k') => kill(vm, pid),
            Some(b'n') => {}
            Some(_) => return,
        }
    }
}

/// A `kill` exit signal from `init`.
fn kill(vm: &BreakVm, pid: RawWord) {
    let from = vm
        .dir
        .whereis_name(vm.atoms.intern("init"))
        .unwrap_or(RawWord::nil());
    let mut owner = RegionOwner::with_capacity(4, 0);
    let reason = DetachedTerm::from_owner(&mut owner, RawWord::atom(vm.atoms.intern("kill")));
    let _ = vm.dir.send_signal(
        pid,
        SignalEnvelope::Exit {
            from,
            reason,
            linked: false,
            direct_kill: true,
            seq_token: None,
        },
    );
}

/// `break.c::loaded` for an interactive dump.
///
/// The byte counts sum each module's instruction storage and literal-pool
/// slots, a DREAM storage estimate rather than an OTP code-length comparison.
fn loaded(vm: &BreakVm) -> String {
    let cs = vm.code.current();
    let size = |m: &dreamvm_core_code::CodeModule| {
        m.insns.len() * std::mem::size_of::<dreamvm_core_code::Insn>()
            + m.literal_pool.len() * std::mem::size_of::<RawWord>()
    };
    let mut modules: Vec<(String, usize, usize)> = cs
        .loaded_module_atoms()
        .into_iter()
        .map(|atom| {
            let current = cs
                .active_id_of(atom)
                .and_then(|id| cs.get_by_id(id))
                .map_or(0, size);
            let old = cs.get_old(atom).map_or(0, |m| size(m));
            (atom_text(vm, atom), current, old)
        })
        .collect();
    modules.sort();
    let current: usize = modules.iter().map(|m| m.1).sum();
    let old: usize = modules.iter().map(|m| m.2).sum();
    let mut out = format!(
        "Current code: {current} bytes (instruction + literal storage, estimate)\n\
         Old code: {old} bytes (instruction + literal storage, estimate)\n"
    );
    for (name, current, old) in modules {
        if old == 0 {
            let _ = writeln!(out, "{name} {current}");
        } else {
            let _ = writeln!(out, "{name} {current} ({old} old)");
        }
    }
    out
}

/// `dist.c::distribution_info` for a node that is not distributed.
fn distribution_info(vm: &BreakVm) -> String {
    let node = atom_text(vm, vm.dir.local_node_atom());
    if vm.atoms.resolve(vm.dir.local_node_atom()).as_deref() == Some("nonode@nohost") {
        format!("=node:{node}\n=no_distribution\n")
    } else {
        format!("=node:{node}\nAlive but not holding any connections \n")
    }
}

/// `erl_db.c::db_info` with every table shown.
#[cfg(feature = "ets")]
fn db_info(vm: &BreakVm) -> String {
    use dreamvm_ets::{AccessMode, TableType, WriteConcurrency};

    let mut out = String::new();
    for table in vm.ets.tables() {
        let name = atom_text(vm, table.name_atom());
        let tid = if table.named_table() {
            name.clone()
        } else {
            format!("#Ref<0.0.0.{}>", table.tid_ref_id())
        };
        let kind = match table.table_type() {
            TableType::Set => "set",
            TableType::OrderedSet => "ordered_set",
            TableType::Bag => "bag",
            TableType::DuplicateBag => "duplicate_bag",
        };
        let protection = match table.access() {
            AccessMode::Public => "public",
            AccessMode::Protected => "protected",
            AccessMode::Private => "private",
        };
        let write = match table.write_concurrency() {
            WriteConcurrency::Off => "false",
            WriteConcurrency::On => "true",
            WriteConcurrency::Auto => "auto",
            WriteConcurrency::ExplicitLocks(_) => "true",
        };
        let _ = write!(
            out,
            "=ets:{}\nSlot: {}\nTable: {tid}\nName: {name}\nObjects: {}\nWords: {}\n\
             Type: {kind}\nProtection: {protection}\nCompressed: {}\n\
             Write Concurrency: {write}\nRead Concurrency: {}\n",
            pid_text(table.owner_pid()),
            table.tid_ref_id(),
            table.len(),
            table.memory_words(),
            table.compressed(),
            table.read_concurrency(),
        );
    }
    out
}

#[cfg(not(feature = "ets"))]
fn db_info(_vm: &BreakVm) -> String {
    String::new()
}

/// `io.c::print_port_info` for the ports DREAM records.
#[cfg(feature = "ports")]
fn port_info(vm: &BreakVm) -> String {
    let mut out = String::new();
    for port in vm.ports.live_ports() {
        let Some(info) = vm.ports.port_info(port) else {
            continue;
        };
        let _ = writeln!(out, "=port:#Port<0.{}>", info.local_id);
        let _ = writeln!(out, "Slot: {}", info.local_id);
        if info.connected_owner.as_pid().is_some() {
            let _ = writeln!(out, "Connected: {}", pid_text(info.connected_owner));
        }
        if !info.links.is_empty() {
            let links: Vec<String> = info.links.iter().map(|p| pid_text(*p)).collect();
            let _ = writeln!(out, "Links: {}", links.join(","));
        }
    }
    out
}

#[cfg(not(feature = "ports"))]
fn port_info(_vm: &BreakVm) -> String {
    String::new()
}

/// `break.c::info`, from the counters DREAM keeps: `erts_memory`'s items as
/// `erlang:memory/0` reports them, and the atom and module tables' limit and
/// entries. The hash-table statistics, the export, register, fun, node and
/// distribution tables, and the allocator sections have no reader here.
fn info(vm: &BreakVm) -> String {
    let mut out = String::from("=memory\n");
    for (item, bytes) in dreamvm_core_exec::beam_ops::memory_items(&vm.dir, &vm.atoms) {
        let _ = writeln!(out, "{item}: {bytes}");
    }
    let _ = write!(
        out,
        "=index_table:atom_tab\nlimit: {}\nentries: {}\n",
        vm.atoms.limit().reported(),
        vm.atoms.count()
    );
    let _ = write!(
        out,
        "=index_table:module_code\nentries: {}\n",
        vm.code.current().loaded_module_atoms().len()
    );
    out
}
