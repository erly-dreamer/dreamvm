//! Allocator capability queries without synthetic carrier measurements.
//!
//! DREAM uses Rust's global allocator and has no ERTS allocation utilities.
//! Recognized ERTS-specific allocators report `false`. The `sys_alloc` result
//! reports enabled Rust global allocation options, without invented counters.

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection, NativeOutcome, TermRefListItem,
    TermRefListVisit,
};
use dreamvm_term::{LexicalTermClass, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

// erl_alloc.c::erts_alloc_util_allocators excludes sys_alloc and test_alloc.
const UTIL_NAMES: [&str; 10] = [
    "temp_alloc",
    "sl_alloc",
    "std_alloc",
    "ll_alloc",
    "eheap_alloc",
    "ets_alloc",
    "fix_alloc",
    "literal_alloc",
    "binary_alloc",
    "driver_alloc",
];
const NAMES: [&str; 15] = [
    "temp_alloc",
    "sl_alloc",
    "std_alloc",
    "ll_alloc",
    "eheap_alloc",
    "ets_alloc",
    "fix_alloc",
    "literal_alloc",
    "binary_alloc",
    "driver_alloc",
    "test_alloc",
    "sys_alloc",
    "mseg_alloc",
    "erts_mmap",
    "alloc_util",
];

enum Request {
    Names,
    Single {
        name: usize,
        sizes: bool,
    },
    List {
        names: [usize; 15],
        len: usize,
        sizes: bool,
    },
}

fn projection<T>(value: Result<T, RegionSetTermProjectionRejection>) -> Result<T, ExceptionSpec> {
    value.map_err(crate::arith::selected_projection_exception)
}

/// Handle the allocator portion of the canonical `system_info/1` producer.
///
/// Unrelated selectors remain with that producer. Name validation follows
/// `erl_alloc.c::erts_request_alloc_info`, including duplicate rejection.
pub(crate) fn selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<NativeOutcome<'call>> {
    let parsed = args.with_term_ref(0, |value| -> Result<Option<Request>, ExceptionSpec> {
        if let Some(atom) = projection(value.as_atom())? {
            return Ok((atom.as_str() == "alloc_util_allocators").then_some(Request::Names));
        }
        let LexicalTermClass::Tuple { arity } = projection(value.class())? else {
            return Ok(None);
        };
        if arity == 0 {
            return Ok(None);
        }
        let head = projection(value.with_tuple_element(0, |head| head.as_atom()))?
            .ok_or(ExceptionSpec::RustPanic)?;
        let Some(head) = projection(head)? else {
            return Ok(None);
        };
        let sizes = match head.as_str() {
            "allocator" => false,
            "allocator_sizes" => true,
            _ => return Ok(None),
        };
        if arity != 2 {
            return Err(ExceptionSpec::Badarg);
        }
        let request = projection(value.with_tuple_element(
            1,
            |target| -> Result<Request, ExceptionSpec> {
                if let Some(atom) = projection(target.as_atom())? {
                    let name = NAMES
                        .iter()
                        .position(|name| *name == atom.as_str())
                        .ok_or(ExceptionSpec::Badarg)?;
                    return Ok(Request::Single { name, sizes });
                }
                match projection(target.class())? {
                    LexicalTermClass::Nil => return Err(ExceptionSpec::Badarg),
                    LexicalTermClass::ListCell => {}
                    _ => return Err(ExceptionSpec::ErrorName("function_clause")),
                }
                let mut names = [0; 15];
                let mut len = 0;
                let mut seen = 0u16;
                let mut failure = None;
                let walk = projection(target.visit_list(NAMES.len() + 1, |item| {
                    let result = match item {
                        TermRefListItem::Element(term) => {
                            projection(term.as_atom()).and_then(|atom| {
                                let atom = atom.ok_or(ExceptionSpec::Badarg)?;
                                let index = NAMES
                                    .iter()
                                    .position(|name| *name == atom.as_str())
                                    .ok_or(ExceptionSpec::Badarg)?;
                                if seen & (1 << index) != 0 {
                                    return Err(ExceptionSpec::Badarg);
                                }
                                seen |= 1 << index;
                                names[len] = index;
                                len += 1;
                                Ok(())
                            })
                        }
                        TermRefListItem::ImproperTail(_) => Err(ExceptionSpec::Badarg),
                    };
                    match result {
                        Ok(()) => true,
                        Err(error) => {
                            failure = Some(error);
                            false
                        }
                    }
                }))?;
                if let Some(error) = failure {
                    return Err(error);
                }
                if !matches!(walk, TermRefListVisit::Proper { .. }) {
                    return Err(ExceptionSpec::Badarg);
                }
                Ok(Request::List { names, len, sizes })
            },
        ))?
        .ok_or(ExceptionSpec::RustPanic)?;
        request.map(Some)
    });
    let request = match parsed {
        Ok(Ok(Some(request))) => request,
        Ok(Ok(None)) => return None,
        Ok(Err(error)) => {
            return Some(
                call.raise(error)
                    .expect("allocator query retains its exception terminal"),
            )
        }
        Err(error) => {
            return Some(
                call.raise(crate::arith::selected_access_exception(error))
                    .expect("allocator access retains its exception terminal"),
            )
        }
    };
    let result = call.return_built(args, &[], move |builder| {
        // The unique accepted catalogue bounds this builder semantically.
        let names = match request {
            Request::Names => {
                let mut result = builder.nil()?;
                for name in UTIL_NAMES.into_iter().rev() {
                    let atom = builder.atom(Atom::known(name))?;
                    result = builder.cons(atom, result)?;
                }
                return builder.select(result);
            }
            Request::Single { name, sizes } => ([name; 15], 1, sizes, true),
            Request::List { names, len, sizes } => (names, len, sizes, false),
        };
        let (names, len, sizes, single) = names;
        let mut list = builder.nil()?;
        for index in names[..len].iter().rev().copied() {
            let value = if NAMES[index] == "sys_alloc" {
                let mut information = builder.nil()?;
                if !sizes {
                    let key = builder.atom(Atom::known("m"))?;
                    let implementation = builder.atom(Atom::known("rust_global"))?;
                    let implementation = builder.tuple(&[key, implementation])?;
                    let options = builder.nil()?;
                    let options = builder.cons(implementation, options)?;
                    let key = builder.atom(Atom::known("e"))?;
                    let enabled = builder.atom(Atom::known("true"))?;
                    let enabled = builder.tuple(&[key, enabled])?;
                    let options = builder.cons(enabled, options)?;
                    let key = builder.atom(Atom::known("options"))?;
                    let options = builder.tuple(&[key, options])?;
                    information = builder.cons(options, information)?;
                }
                let instance = builder.atom(Atom::known("instance"))?;
                let zero = builder.unsigned_integer(0)?;
                let instance = builder.tuple(&[instance, zero, information])?;
                let nil = builder.nil()?;
                builder.cons(instance, nil)?
            } else {
                builder.atom(Atom::known("false"))?
            };
            if single {
                return builder.select(value);
            }
            let name = builder.atom(Atom::known(NAMES[index]))?;
            let pair = builder.tuple(&[name, value])?;
            list = builder.cons(pair, list)?;
        }
        builder.select(list)
    });
    Some(result.unwrap_or_else(|rejection| {
        let error = match rejection {
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::Capacity,
            ) => ExceptionSpec::SystemLimit,
            _ => ExceptionSpec::RustPanic,
        };
        call.raise(error)
            .expect("allocator build refusal retains its exception terminal")
    }))
}
