//! Ad-hoc probe: dump the IR instruction at a specific IP for a named
//! function in a real OTP `.beam`. Used to trace the iter-37 wedge surface
//! to a specific BEAM bytecode instruction.
//!
//! `#[ignore]`'d; run with `cargo test -p dreamvm --test iter37_ir_dump -- --ignored --nocapture`.

use std::path::PathBuf;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, lower};

struct SchedAtomLowerer<'a>(&'a AtomTable);

impl AtomLowerer for SchedAtomLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn module_path(module: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1/lib");
    for entry in std::fs::read_dir(&root).ok()?.flatten() {
        let p = entry.path().join("ebin").join(format!("{module}.beam"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[test]
#[ignore]
fn dump_ip_in_function() {
    // Configure via env vars at run time so the same test can target any IP.
    let module_name = std::env::var("DUMP_MODULE").unwrap_or_else(|_| "erlang".to_string());
    let target_ip: usize = std::env::var("DUMP_IP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(989);
    let context: usize = std::env::var("DUMP_CONTEXT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);

    let path = module_path(&module_name)
        .unwrap_or_else(|| panic!("module {module_name}.beam not found in mise OTP install"));
    let bytes = std::fs::read(&path).expect("read beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let m = lower(&repr, &SchedAtomLowerer(&atom_table), &bif_table).expect("lower");

    // Identify the surrounding function for `target_ip`.
    if let Some(func) = m.function_at_ip(target_ip) {
        eprintln!(
            "function at ip={target_ip}: {}:{}/{}",
            m.name.atom().as_str(),
            func.name.atom().as_str(),
            func.arity
        );
        if let Some(entry_off) = m.label_offsets.get(&func.entry).copied() {
            eprintln!(
                "  function entry label: {} offset: {entry_off}",
                func.entry.0
            );
        }
    } else {
        eprintln!("function at ip={target_ip}: <none>");
    }

    // Dump every entry for a given function name + arity.
    if let Ok(fname) = std::env::var("DUMP_FN_NAME") {
        let farity: u32 = std::env::var("DUMP_FN_ARITY")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        for f in &m.functions {
            if f.name.atom().as_str() == fname && f.arity == farity {
                let off = m.label_offsets.get(&f.entry).copied();
                eprintln!(
                    "  function {}:{}/{} entry label: {} offset: {off:?}",
                    m.name.atom().as_str(),
                    f.name.atom().as_str(),
                    f.arity,
                    f.entry.0
                );
            }
        }
    }
    eprintln!("  context window ip-{context}..ip+{context}:\n");

    let start = target_ip.saturating_sub(context);
    let end = (target_ip + context + 1).min(m.instructions.len());
    for ip in start..end {
        let marker = if ip == target_ip { ">>>" } else { "   " };
        eprintln!("  {marker} ip={ip:5}: {:?}", m.instructions[ip]);
    }

    // Dump a specific label's offset.
    if let Ok(label_str) = std::env::var("DUMP_LABEL") {
        let n: u32 = label_str.parse().expect("DUMP_LABEL parses");
        match m.label_offsets.get(&dreamvm_ir::Label(n)) {
            Some(off) => eprintln!("  label_offsets[{n}] = {off}"),
            None => eprintln!("  label_offsets[{n}] = <none>"),
        }
    }

    // Scan all instructions for references to a given label number, so we
    // can identify what jumps into a label (and from where).
    if let Ok(ref_label) = std::env::var("DUMP_LABEL_REFS") {
        let target: u32 = ref_label.parse().expect("DUMP_LABEL_REFS parses");
        eprintln!("\n  IR references to label {target}:");
        for (ip, instr) in m.instructions.iter().enumerate() {
            let repr = format!("{instr:?}");
            if repr.contains(&format!("Label({target})"))
                || repr.contains(&format!("Label {{ n: {target} }}"))
                || repr.contains(&format!("Label(n: {target}"))
            {
                eprintln!("    ip={ip:5}: {repr}");
            }
        }
    }

    // Scan label_offsets for any label that resolves to a given IP (so we
    // can spot duplicate label_offsets entries pointing at the same IP).
    if let Ok(target_ip_str) = std::env::var("DUMP_IP_LABELS") {
        let target: usize = target_ip_str.parse().expect("DUMP_IP_LABELS parses");
        eprintln!("\n  labels that resolve to ip={target}:");
        let mut found = false;
        for (label, off) in m.label_offsets.iter() {
            if *off == target {
                eprintln!("    Label({}) -> ip={target}", label.0);
                found = true;
            }
        }
        if !found {
            eprintln!("    <none>");
        }
    }

    // Also dump every function-entry label_offset for diagnostic context.
    if std::env::var("DUMP_ENTRIES").is_ok() {
        eprintln!("\n  function entries (sorted by offset):");
        let mut entries: Vec<(usize, &str, u32)> = m
            .functions
            .iter()
            .filter_map(|f| {
                let off = *m.label_offsets.get(&f.entry)?;
                Some((off, f.name.atom().as_str(), f.arity))
            })
            .collect();
        entries.sort_by_key(|(off, _, _)| *off);
        for (off, name, arity) in entries {
            eprintln!("    offset={off:5}  {name}/{arity}");
        }
    }
}
