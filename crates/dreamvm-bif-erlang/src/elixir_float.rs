//! `Elixir.Float` module BIFs (v0.5 Phase 5 iter 6).
//!
//! Elixir.Float.beam cannot be IR-lowered because of opcode 118
//! (`bs_get_float2`, used by `Float.parse/1`'s binary syntax) -- the same
//! KnownGap that pinned `rand.beam`. Phase 5's Phoenix.PubSub.Supervisor:init/1
//! calls `Float.ceil/1` to size its registry partition count, so a native
//! intercept for the minimal Float surface unblocks the boot path without
//! adding the bs_get_float2 IR variant.
//!
//! Coverage today: `ceil/1`, `ceil/2`, `floor/1`, `floor/2`, `round/1`,
//! `round/2`. `parse/1` and `to_string/1,2` need real Float.beam (which
//! needs the opcode) and are deferred.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

pub const ELIXIR_FLOAT_COST: u32 = 1;

fn as_float(t: &Term) -> Option<f64> {
    match &t.0 {
        Repr::Float(f) => Some(*f),
        Repr::Int(i) => Some(*i as f64),
        _ => None,
    }
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "ceil", arity = 1, cost = 1)]
pub fn bif_elixir_float_ceil_1(n: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    Ok(Term(Repr::Float(f.ceil())))
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "ceil", arity = 2, cost = 1)]
pub fn bif_elixir_float_ceil_2(n: Term, precision: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    let p = match &precision.0 {
        Repr::Int(i) if *i >= 0 && *i <= 15 => *i as i32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let scale = 10f64.powi(p);
    Ok(Term(Repr::Float((f * scale).ceil() / scale)))
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "floor", arity = 1, cost = 1)]
pub fn bif_elixir_float_floor_1(n: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    Ok(Term(Repr::Float(f.floor())))
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "floor", arity = 2, cost = 1)]
pub fn bif_elixir_float_floor_2(n: Term, precision: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    let p = match &precision.0 {
        Repr::Int(i) if *i >= 0 && *i <= 15 => *i as i32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let scale = 10f64.powi(p);
    Ok(Term(Repr::Float((f * scale).floor() / scale)))
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "round", arity = 1, cost = 1)]
pub fn bif_elixir_float_round_1(n: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    // Elixir's Float.round/1 uses banker's rounding (half-to-even) on .5.
    let r = if (f - f.trunc()).abs() == 0.5 {
        let t = f.trunc();
        if (t as i64) % 2 == 0 {
            t
        } else {
            t + f.signum()
        }
    } else {
        f.round()
    };
    Ok(Term(Repr::Float(r)))
}

#[dreamvm_bif_macro::bif(module = "Elixir.Float", name = "round", arity = 2, cost = 1)]
pub fn bif_elixir_float_round_2(n: Term, precision: Term) -> Result<Term, Exception> {
    let f = as_float(&n).ok_or_else(Exception::badarg_no_interner)?;
    let p = match &precision.0 {
        Repr::Int(i) if *i >= 0 && *i <= 15 => *i as i32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let scale = 10f64.powi(p);
    Ok(Term(Repr::Float((f * scale).round() / scale)))
}
