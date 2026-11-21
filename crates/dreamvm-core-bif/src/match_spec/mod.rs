//! `erlang:match_spec_test/3`: lint and run an ETS or trace match specification.
//!
//! [`term`] is the owned term model, [`lint`] ports the compiler's checks and
//! their messages from OTP's `erl_db_util.c`, [`eval`] runs a spec that passed
//! them, and [`heap`] moves terms between the process heap and that model.

mod bif;
pub mod eval;
mod heap;
pub mod lint;
pub mod term;

pub use heap::{MatchSpecTestError, ProcessView, SeqTokenView, match_spec_test};
