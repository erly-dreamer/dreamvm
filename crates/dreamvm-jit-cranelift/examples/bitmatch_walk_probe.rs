//! Focused `jit_bitmatch:sum32/2` process-counter probe.
//!
//! This executable is a maintainer measurement subject, not a public example.
//! It loads the committed real-BEAM fixture, warms one stable module generation,
//! and then performs an exact number of complete 32-bit field walks. The JIT
//! mode requires the opt-in native-completion counter so a measurement cannot
//! silently report interpreter fallback as native execution.

#![allow(missing_docs)]

#[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
mod enabled {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{AtomLowerer, DreamModule, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_term::{AtomIndex, Term};

    const WARMUP_CALLS: usize = 16;

    struct TableLowerer<'a>(&'a AtomTable);

    impl AtomLowerer for TableLowerer<'_> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
            self.0.intern(atom.as_str()).expect("intern must succeed")
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Mode {
        Interpreter,
        Jit,
    }

    impl Mode {
        fn parse(value: &str) -> Result<Self, String> {
            match value {
                "interp" => Ok(Self::Interpreter),
                "jit" => Ok(Self::Jit),
                other => Err(format!(
                    "unknown mode `{other}`; expected `interp` or `jit`"
                )),
            }
        }

        const fn name(self) -> &'static str {
            match self {
                Self::Interpreter => "interp",
                Self::Jit => "jit",
            }
        }
    }

    struct Options {
        mode: Mode,
        bytes: usize,
        iterations: usize,
    }

    impl Options {
        fn parse() -> Result<Self, String> {
            let mut args = std::env::args().skip(1);
            let mode = Mode::parse(
                &args
                    .next()
                    .ok_or_else(|| format!("missing mode; {}", usage()))?,
            )?;
            let bytes = parse_usize(args.next(), "bytes")?;
            let iterations = parse_usize(args.next(), "iterations")?;
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument `{extra}`; {}", usage()));
            }
            if bytes == 0 || bytes % 4 != 0 {
                return Err(format!(
                    "bytes must be a positive multiple of four, got {bytes}"
                ));
            }
            Ok(Self {
                mode,
                bytes,
                iterations,
            })
        }
    }

    fn parse_usize(value: Option<String>, name: &str) -> Result<usize, String> {
        let value = value.ok_or_else(|| format!("missing {name}; {}", usage()))?;
        value
            .parse::<usize>()
            .map_err(|_| format!("invalid {name} `{value}`; expected an unsigned integer"))
    }

    fn usage() -> &'static str {
        "usage: bitmatch_walk_probe <interp|jit> <bytes> <iterations>"
    }

    fn load(atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_bitmatch"))
            .expect("parse jit_bitmatch.beam");
        lower(&repr, &TableLowerer(atoms), bifs).expect("lower jit_bitmatch.beam")
    }

    fn seed_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|index| (index % 256) as u8).collect()
    }

    fn expected_sum(bytes: &[u8]) -> i64 {
        i64::from(bytes.chunks_exact(4).fold(0_u32, |acc, field| {
            acc.wrapping_add(u32::from_be_bytes(
                field.try_into().expect("one exact four-byte field"),
            ))
        }))
    }

    fn call_sum32(
        module: &Arc<DreamModule>,
        sum32: &AtomIndex,
        bifs: &Arc<BifTable>,
        epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        binary: &Term,
    ) -> Term {
        let args = [binary.clone(), Term::int(0)];
        dreamvm_interp::call_function_shared_with_epoch_and_bif_table(
            Arc::clone(module),
            sum32.clone(),
            &args,
            bifs,
            Arc::clone(epoch),
        )
        .expect("jit_bitmatch:sum32/2 must complete")
    }

    fn checked_sum32(
        module: &Arc<DreamModule>,
        sum32: &AtomIndex,
        bifs: &Arc<BifTable>,
        epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        binary: &Term,
        expected: i64,
    ) -> i64 {
        let result = call_sum32(module, sum32, bifs, epoch, binary);
        let value = result
            .as_int()
            .expect("jit_bitmatch:sum32/2 must return an integer");
        assert_eq!(value, expected, "jit_bitmatch:sum32/2 result changed");
        value
    }

    pub fn run() -> Result<(), String> {
        let options = Options::parse()?;
        let atoms = AtomTable::default();
        let bifs = Arc::new(BifTable::new());
        let module = Arc::new(load(&atoms, &bifs));
        let sum32 = atoms.intern("sum32").expect("intern sum32");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());

        if options.mode == Mode::Jit {
            dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
        }

        let warmup_bytes = vec![0_u8, 0, 0, 1];
        let warmup_binary = Term::binary(warmup_bytes.clone());
        let cache_before = dreamvm_jit_cranelift::jit_cache_insertions();
        let native_before = dreamvm_jit_cranelift::dynamic_entry_native_completions();
        for _ in 0..WARMUP_CALLS {
            checked_sum32(
                &module,
                &sum32,
                &bifs,
                &epoch,
                &warmup_binary,
                expected_sum(&warmup_bytes),
            );
        }
        let warmup_cache_insertions = dreamvm_jit_cranelift::jit_cache_insertions() - cache_before;
        let warmup_native_completions =
            dreamvm_jit_cranelift::dynamic_entry_native_completions() - native_before;

        match options.mode {
            Mode::Jit => {
                if warmup_cache_insertions == 0 || warmup_native_completions == 0 {
                    return Err(format!(
                        "JIT warmup did not enter native code: cache_insertions={warmup_cache_insertions} native_completions={warmup_native_completions}"
                    ));
                }
            }
            Mode::Interpreter => {
                if warmup_cache_insertions != 0 || warmup_native_completions != 0 {
                    return Err(format!(
                        "interpreter control unexpectedly entered native code: cache_insertions={warmup_cache_insertions} native_completions={warmup_native_completions}"
                    ));
                }
            }
        }

        let input_bytes = seed_bytes(options.bytes);
        let expected = expected_sum(&input_bytes);
        let input = Term::binary(input_bytes);
        let measure_native_before = dreamvm_jit_cranelift::dynamic_entry_native_completions();
        let mut result = expected;
        for _ in 0..options.iterations {
            result = checked_sum32(&module, &sum32, &bifs, &epoch, &input, expected);
        }
        let measurement_native_completions =
            dreamvm_jit_cranelift::dynamic_entry_native_completions() - measure_native_before;

        if options.iterations > 0 {
            match options.mode {
                Mode::Jit if measurement_native_completions == 0 => {
                    return Err("JIT measurement completed without a native completion".to_owned());
                }
                Mode::Interpreter if measurement_native_completions != 0 => {
                    return Err(format!(
                        "interpreter measurement recorded {measurement_native_completions} native completions"
                    ));
                }
                _ => {}
            }
        }

        let fields = options
            .bytes
            .checked_div(4)
            .and_then(|per_iteration| per_iteration.checked_mul(options.iterations))
            .ok_or_else(|| "field count overflowed usize".to_owned())?;
        println!(
            "mode={} bytes={} iterations={} fields={} result={} warmup_cache_insertions={} warmup_native_completions={} measurement_native_completions={}",
            options.mode.name(),
            options.bytes,
            options.iterations,
            fields,
            result,
            warmup_cache_insertions,
            warmup_native_completions,
            measurement_native_completions,
        );
        Ok(())
    }
}

#[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
fn main() {
    if let Err(error) = enabled::run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}

#[cfg(not(all(feature = "unsafe-jit", feature = "test-observability")))]
fn main() {
    eprintln!("error: bitmatch_walk_probe requires --features unsafe-jit,test-observability");
    std::process::exit(2);
}
