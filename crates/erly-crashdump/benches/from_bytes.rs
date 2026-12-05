//! Criterion benchmarks for `erly_crashdump::from_bytes`.

use criterion::{Criterion, criterion_group, criterion_main};

/// Build a synthetic crash dump of approximately the requested size.
///
/// The dump has a valid header and a large `=atoms` section filled with
/// synthetic atom names. Sized to exercise the linear-scan hot path without
/// committing a large binary to the repository.
fn synthetic_dump(target_bytes: usize) -> Vec<u8> {
    let mut out = String::with_capacity(target_bytes + 4096);

    // Header section. `Atoms:` is patched after we know the actual atom count.
    out.push_str("=erl_crash_dump:0.5\n");
    out.push_str("Wed Jan  1 00:00:00 2025\n");
    out.push_str("Slogan: bench\n");
    out.push_str("System version: Erlang/OTP 28 [erts-16.2]\n");
    out.push_str("Taints: \n");
    // Placeholder: replaced below with the actual count.
    let atoms_line_offset = out.len();
    out.push_str("Atoms: 00000000\n");
    out.push_str("Calling Thread: scheduler:1\n");

    // Memory section.
    out.push_str("=memory\n");
    out.push_str("total: 48000000\n");
    out.push_str("processes: 12000000\n");
    out.push_str("system: 36000000\n");
    out.push_str("atom: 300000\n");
    out.push_str("binary: 50000\n");
    out.push_str("code: 6000000\n");
    out.push_str("ets: 400000\n");

    // Loaded modules section.
    out.push_str("=loaded_modules\n");
    out.push_str("Current code: 5000000\n");
    out.push_str("Old code: 0\n");

    // No-distribution marker.
    out.push_str("=no_distribution\n");

    // Atoms section: fill up to target_bytes.
    out.push_str("=atoms\n");
    let mut atom_idx = 0u64;
    while out.len() < target_bytes {
        out.push_str(&format!("bench_atom_{atom_idx}\n"));
        atom_idx += 1;
    }

    out.push_str("=end\n");

    // Patch the `Atoms:` line with the actual generated count, right-padded
    // with spaces so the line length is unchanged.
    let count_str = atom_idx.to_string();
    let placeholder = "00000000";
    assert!(
        count_str.len() <= placeholder.len(),
        "atom count {} overflows placeholder width {}",
        count_str,
        placeholder.len()
    );
    let padded = format!("{:<width$}", count_str, width = placeholder.len());
    let target = format!("Atoms: {placeholder}\n");
    let replacement = format!("Atoms: {padded}\n");
    out.replace_range(
        atoms_line_offset..atoms_line_offset + target.len(),
        &replacement,
    );

    out.into_bytes()
}

fn section_dense_dump(section_count: usize) -> Vec<u8> {
    let mut out = String::with_capacity(section_count * 16);
    out.push_str("=erl_crash_dump:0.5\n");
    out.push_str("Wed Jan  1 00:00:00 2025\n");
    out.push_str("Slogan: bench\n");
    out.push_str("System version: Erlang/OTP 28 [erts-16.2]\n");
    out.push_str("Atoms: 0\n");
    out.push_str("Calling Thread: scheduler:1\n");
    for index in 0..section_count {
        out.push_str(&format!("=other:{index}\n"));
    }
    out.push_str("=proc_heap:<0.42.0>\n");
    out.push_str("=end\n");
    out.into_bytes()
}

fn bench_from_bytes(c: &mut Criterion) {
    // Scope the 100 MB fixture to its measurement so the later,
    // section-dense cases do not hold it in memory.
    {
        let dump_100mb = synthetic_dump(100 * 1024 * 1024);

        c.bench_function("from_bytes_100mb", |b| {
            b.iter(|| {
                let result = erly_crashdump::from_bytes(std::hint::black_box(&dump_100mb));
                assert!(result.is_ok());
            });
        });
    }

    let section_dense = section_dense_dump(20_000);
    c.bench_function("from_bytes_20k_sections", |b| {
        b.iter(|| {
            let result = erly_crashdump::from_bytes(std::hint::black_box(&section_dense));
            assert!(result.is_ok());
        });
    });

    let parsed = erly_crashdump::from_bytes(&section_dense).expect("valid benchmark dump");
    c.bench_function("parse_proc_heap_among_20k_sections", |b| {
        b.iter(|| {
            let result = parsed.parse_proc_heap(std::hint::black_box("<0.42.0>"));
            assert!(result.is_some());
        });
    });
}

criterion_group!(benches, bench_from_bytes);
criterion_main!(benches);
