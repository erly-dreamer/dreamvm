#![allow(missing_docs)]

mod byte_range;
#[cfg(any(feature = "erlang", feature = "elixir", feature = "gleam"))]
mod determinism;
#[cfg(any(feature = "erlang", feature = "gleam"))]
mod error_snippet;
#[cfg(feature = "erlang")]
mod incremental;
mod language_detect;
mod line_map;
mod parse_smoke;
#[cfg(any(feature = "erlang", feature = "elixir", feature = "gleam"))]
mod roundtrip;

#[cfg(feature = "elixir")]
mod elixir_quoted_forms;
#[cfg(feature = "elixir")]
mod elixir_quoted_names;
#[cfg(feature = "elixir")]
mod elixir_quoted_positions;
#[cfg(feature = "elixir")]
mod elixir_quoted_realfixture;

#[cfg(feature = "exdoc")]
mod exdoc_bodies;
#[cfg(feature = "exdoc")]
mod exdoc_positions;
#[cfg(feature = "exdoc")]
mod exdoc_realfixture;
#[cfg(feature = "exdoc")]
mod exdoc_recognition;
