//! `erl_debugger` breakpoint-ENUMERATION differential test (OTP 28+ line
//! debugger).
//!
//! Covers what the debugger can see BEFORE it arms anything:
//! `erl_debugger:breakpoints/1,3` enumeration, and `erl_debugger:breakpoint/3`'s
//! line-level verdict taxonomy -- the split between "no such line"
//! (`{badkey, Line}`) and "that line cannot hold a breakpoint"
//! (`{unsupported, Line}`).
//!
//! Both verdicts come from the module's line table plus its `+beam_debug_info`
//! `debug_line` markers, which `dreamvm-ir` retains at lowering into
//! `DreamModule::line_map` / `DreamModule::breakpoint_lines`. The three modules
//! in one run cover all three instrumentation states:
//!
//! - `erl_debugger_breakpoints_test` -- `erlc +beam_debug_info`: armable lines.
//! - `cover_target` -- `cover:compile_beam/1`: `executable_line` markers put the
//!   lines in the location table but arm nothing, so line 5 is `unsupported`.
//! - `factorial` -- plain `erlc`: line 5 is not in the location table at all, so
//!   it is `badkey`.
//!
//! The fixture returns a map-free normalisation of every answer, so the two
//! runtimes compare term for term without depending on map iteration order.
//!
//! OTP 29.0.5 oracle, captured live from the SAME `.beam` fixtures under
//! `erl +D` (see [`OTP_29_0_5_ORACLE`]).

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

const FIXTURE: &str = "erl_debugger_breakpoints_test";

/// `erl_debugger_breakpoints_test:probe([cover_target, factorial])` under
/// OTP 29.0.5 started with `erl +D`, the three fixture `.beam` files loaded via
/// `code:load_abs/1`, printed with `~0p`. Registering a debugger process first
/// does not change the answer (verified), so neither run does.
const OTP_29_0_5_ORACLE: &str = concat!(
    "[{self_all,{ok,[{{'-norm/1-lc$^0/1-0-',1},[]},",
    "{{'-norm/1-lc$^1/1-1-',1},[]},",
    "{{'-norm/1-lc$^2/1-2-',1},[]},",
    "{{'-probe/1-lc$^0/1-0-',1},[{54,false}]},",
    "{{module_info,0},[]},{{module_info,1},[]},",
    "{{norm,1},[{30,false},{31,false},{32,false},{33,false}]},",
    "{{probe,1},[{39,false},{55,false},{56,false}]},",
    "{{target,1},[{36,false}]}]}},",
    "{self_target,{ok,[{36,false}]}},",
    "{self_probe,{ok,[{39,false},{55,false},{56,false}]}},",
    "{no_such_fun,{error,{badkey,{nope,9}}}},",
    "{unloaded_1,{error,badkey}},",
    "{unloaded_3,{error,{badkey,no_such_module_xyzzy}}},",
    "{arm_body,ok},",
    "{armed_target,{ok,[{36,true}]}},",
    "{disarm_body,ok},",
    "{disarmed_target,{ok,[{36,false}]}},",
    "{head_line,{error,{unsupported,35}}},",
    "{blank_line,{error,{badkey,37}}},",
    "{past_eof,{error,{badkey,9999}}},",
    "{unloaded_bp,{error,{badkey,no_such_module_xyzzy}}},",
    "{{other,cover_target},{ok,[{{classify,1},[]},{{fib,1},[]},",
    "{{module_info,0},[]},{{module_info,1},[]},{{run,0},[]},",
    "{{sum_list,1},[]},{{sum_list,2},[]}]},{error,{unsupported,5}}},",
    "{{other,factorial},{ok,[{{fact,1},[]},{{module_info,0},[]},",
    "{{module_info,1},[]}]},{error,{badkey,5}}}]",
);

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::Nil, |tail, head| cons(head, tail))
}

#[test]
fn breakpoint_enumeration_and_line_verdicts_match_otp() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    for fixture in [FIXTURE, "cover_compiled", "factorial"] {
        harness
            .load_fixture(fixture)
            .unwrap_or_else(|e| panic!("{fixture} fixture must load: {e}"));
    }

    let others = list(vec![atom("cover_target"), atom("factorial")]);
    let result = harness
        .run_scheduled_etf(FIXTURE, "probe", &[others])
        .result
        .map(portable)
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "probe/1 raised {class:?}: {:?}, stacktrace: {:?}",
                        portable(reason),
                        portable(stacktrace),
                    )
                }
                error => panic!("probe/1 failed: {error}"),
            },
            error => panic!("probe/1 failed: {error}"),
        });

    let expected = parse_term_notation(OTP_29_0_5_ORACLE).expect("the oracle term parses");

    assert_eq!(
        result, expected,
        "erl_debugger breakpoint enumeration + line-verdict taxonomy must match \
         OTP 29.0.5 (erl +D) on the same .beam fixtures"
    );
}
