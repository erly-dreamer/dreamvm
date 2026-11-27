//! Compile cost against module size, for choosing the JIT's module admission
//! bound (`JIT_MODULE_INSN_LIMIT`).
//!
//! The JIT lowers a whole module into one Cranelift function, so its compile
//! cost grows faster than the module's instruction count. This measurement
//! compiles each `.beam` named in `DREAMVM_JIT_CURVE_BEAMS` (`:`-separated) and
//! prints `CURVE <module> <instructions> <milliseconds>`. Run it in release
//! under `perf stat -e instructions:u`, once with `DREAMVM_JIT_CURVE_COMPILE=0`
//! to subtract loading, to get a load-stable cost per module:
//!
//! ```text
//! DREAMVM_JIT_CURVE_BEAMS=<path>.beam DREAMVM_JIT_CURVE_COMPILE=1 \
//!   perf stat -x, -e instructions:u cargo nextest run --release \
//!   -p dreamvm-core-jit --test compile_size_curve --run-ignored all
//! ```

use std::time::Instant;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_jit::compiler::JitCompiler;
use dreamvm_core_word::AtomTable;

#[test]
#[ignore = "measurement: run on demand with DREAMVM_JIT_CURVE_BEAMS"]
fn compile_cost_by_module_size() {
    let Some(paths) = std::env::var_os("DREAMVM_JIT_CURVE_BEAMS") else {
        return;
    };
    let compile = std::env::var("DREAMVM_JIT_CURVE_COMPILE").map_or(true, |v| v != "0");
    let atoms = AtomTable::with_bootstrap();
    let compiler = JitCompiler::new_host(false).expect("host Cranelift");
    for path in std::env::split_paths(&paths) {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let module = load_beam_module(&bytes, &atoms)
            .unwrap_or_else(|e| panic!("load {}: {e:?}", path.display()));
        let started = Instant::now();
        if compile {
            compiler.compile_module(&module).expect("compiles");
        }
        println!(
            "CURVE {} {} {}",
            path.file_stem().unwrap_or_default().to_string_lossy(),
            module.insns.len(),
            started.elapsed().as_millis()
        );
    }
}
