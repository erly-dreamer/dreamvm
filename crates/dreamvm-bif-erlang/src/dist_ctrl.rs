//! `erlang:dist_ctrl_*` BIFs -- the API a custom distribution-transport
//! controller process speaks to the ERTS dist subsystem.
//!
//! DREAM does not implement custom dist transports: it runs distribution
//! via `dreamvm-distribution` + erly-erldist directly. The OTP-default
//! `inet_tcp_dist` / `inet_tls_dist` controllers call these BIFs in their
//! gen_server bodies; DREAM never enters that code path.
//!
//! These stubs exist so auto-loaded OTP modules that reach them get a
//! loud honest error (`badarg`) instead of a silent `undef`. Any caller
//! reaching them in DREAM is itself a bug -- a user who really wants
//! these to work needs an alternate VM.
//!
//! OTP source: `~/github/erlang/otp/erts/preloaded/src/erlang.erl` lines
//! 12369..12534 (six functions, all body `erlang:nif_error(undef)` in OTP
//! itself; the real implementations are C BIFs registered against the
//! same names).

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_symbols::Atom;

fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_input_handler",
    arity = 2,
    cost = 1
)]
pub fn bif_dist_ctrl_input_handler_2(_dhandle: Term, _handler: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_put_data",
    arity = 2,
    cost = 1
)]
pub fn bif_dist_ctrl_put_data_2(_dhandle: Term, _data: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_data", arity = 1, cost = 1)]
pub fn bif_dist_ctrl_get_data_1(_dhandle: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_get_data_notification",
    arity = 1,
    cost = 1
)]
pub fn bif_dist_ctrl_get_data_notification_1(_dhandle: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_get_opt",
    arity = 2,
    cost = 1
)]
pub fn bif_dist_ctrl_get_opt_2(_dhandle: Term, _opt: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_set_opt",
    arity = 3,
    cost = 1
)]
pub fn bif_dist_ctrl_set_opt_3(
    _dhandle: Term,
    _opt: Term,
    _val: Term,
) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    fn make_term() -> Term {
        Term(Repr::Int(0))
    }

    #[test]
    fn input_handler_returns_badarg() {
        assert!(bif_dist_ctrl_input_handler_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn put_data_returns_badarg() {
        assert!(bif_dist_ctrl_put_data_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn get_data_returns_badarg() {
        assert!(bif_dist_ctrl_get_data_1_inner(make_term()).is_err());
    }

    #[test]
    fn get_data_notification_returns_badarg() {
        assert!(bif_dist_ctrl_get_data_notification_1_inner(make_term()).is_err());
    }

    #[test]
    fn get_opt_returns_badarg() {
        assert!(bif_dist_ctrl_get_opt_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn set_opt_returns_badarg() {
        assert!(bif_dist_ctrl_set_opt_3_inner(make_term(), make_term(), make_term()).is_err());
    }
}
