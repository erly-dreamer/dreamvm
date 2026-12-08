# erly-pcre2

Find a repeated word in a log line using the pattern syntax of Erlang's
`re` module. erly-pcre2 gives a Rust program a PCRE2 10.47 engine without
linking a BEAM VM or a system PCRE2 library.

A compiled pattern can serve many searches. Each search keeps its own
state, so a caller can pause a long match and resume from the same point.

## Quick start

Add `erly-pcre2` to your `Cargo.toml`.

```toml
[dependencies]
erly-pcre2 = "0.1"
```

Match a named group and a backreference to that group.

```rust
use erly_pcre2::{Bsr, Code, CompileOptions, Limits, MatchOptions, MatchState, Newline, Step};

fn main() {
    let pattern = Code::compile(
        br"(?<word>\w+)\s+\k<word>",
        CompileOptions::UTF | CompileOptions::UCP,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    let subject = b"hello hello";
    let mut state = MatchState::new(pattern.capture_count() + 1);
    state.reset(&pattern, 0, MatchOptions::EMPTY, Limits::default());

    loop {
        match state.step(&pattern, subject, 1024) {
            Step::Yielded { .. } => continue,
            Step::Match { .. } => break,
            other => panic!("expected a repeated word, got {other:?}"),
        }
    }
    assert_eq!(state.captures().get_by_name(&pattern, "word"), Some((0, 5)));
}
```

The named capture spans the first five bytes. The backreference consumed
the second copy, so changing the second word would change the result of
the whole match.

## Control a search

- `Code::compile` validates the pattern and records its capture groups.
  `CompileOptions`, `Newline`, and `Bsr` select its matching conventions.
- `MatchState::step` takes a work budget and returns a `Step`. On
  `Yielded`, keep the state and subject and schedule another step.
- `Limits` sets resource bounds for the search. After a match, `Captures`
  provides byte spans by group number or name.

The engine is pure Rust, forbids unsafe code, and works on byte slices.
The loop above finishes one search at once. An event loop can do other
work between calls to `step`.

Licensed under `Apache-2.0`.
