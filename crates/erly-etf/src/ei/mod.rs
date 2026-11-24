//! C `erl_interface` (`ei`) text-term parser and printer dialects.
//!
//! - [`ei_term`]: parses the `ei_format` dialect used by `erl_call -a`.
//! - [`ei_print`]: formats a [`Term`](crate::Term) matching `ei_print_term`.

pub mod ei_print;
pub mod ei_term;
