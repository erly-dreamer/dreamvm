//! Multi-language source parse benchmark.

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use erly_source::{Language, parse};

fn synthetic_source(language: Language, declarations: usize) -> String {
    let mut source = String::with_capacity(declarations * 40);
    if language == Language::Erlang {
        source.push_str("-module(bench).\n");
    }
    for index in 0..declarations {
        match language {
            Language::Erlang => {
                source.push_str(&format!("f{index}(Value) -> Value + {index}.\n"));
            }
            Language::Elixir => {
                source.push_str(&format!("def f{index}(value), do: value + {index}\n"));
            }
            Language::Gleam => {
                source.push_str(&format!(
                    "pub fn f{index}(value: Int) -> Int {{ value + {index} }}\n"
                ));
            }
        }
    }
    source
}

fn bench_parse(c: &mut Criterion) {
    let mut group = c.benchmark_group("source_parse_2000_declarations");
    let languages = [
        #[cfg(feature = "erlang")]
        Language::Erlang,
        #[cfg(feature = "elixir")]
        Language::Elixir,
        #[cfg(feature = "gleam")]
        Language::Gleam,
    ];
    for language in languages {
        let source = synthetic_source(language, 2_000);
        group.bench_with_input(
            BenchmarkId::from_parameter(format!("{language:?}").to_lowercase()),
            &source,
            |b, source| {
                b.iter(|| {
                    std::hint::black_box(parse(language, std::hint::black_box(source.as_str())));
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);
