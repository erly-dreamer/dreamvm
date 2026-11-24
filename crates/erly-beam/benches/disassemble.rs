#![allow(missing_docs)]

use criterion::{Criterion, criterion_group, criterion_main};
use erly_beam::ParsedBeam;
use erly_beam::disasm::disassemble;

const LINE_HEAVY: &[u8] = include_bytes!("../tests/fixtures/disasm_corpus_core.beam");

fn bench_disassemble(c: &mut Criterion) {
    let beam = ParsedBeam::parse(LINE_HEAVY).expect("benchmark fixture parses");
    c.bench_function("disassemble_line_heavy_module", |b| {
        b.iter(|| {
            std::hint::black_box(
                disassemble(std::hint::black_box(&beam)).expect("fixture disassembles"),
            );
        });
    });
}

criterion_group!(benches, bench_disassemble);
criterion_main!(benches);
