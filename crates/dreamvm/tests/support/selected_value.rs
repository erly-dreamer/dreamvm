//! Semantic observations for facade integration tests across the runtime cut.

#![allow(dead_code)]

use dreamvm::{Vm, VmError, VmRunValue};

/// Run an entry with portable small integers through its ordinary facade API.
pub fn run_i64(vm: &Vm, module: &str, function: &str, args: &[i64]) -> Result<VmRunValue, VmError> {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let args = args
            .iter()
            .map(|value| dreamvm::OwnedTerm::portable_small(*value).expect("small test input"))
            .collect::<Vec<_>>();
        vm.run_scheduled(module, function, &args)
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let args = args
            .iter()
            .copied()
            .map(dreamvm::Term::from)
            .collect::<Vec<_>>();
        vm.run_scheduled(module, function, &args)
    }
}

/// Run an entry from portable ETF input.
pub fn run_etf(
    vm: &Vm,
    module: &str,
    function: &str,
    args: &[erly_etf::Term],
) -> Result<VmRunValue, VmError> {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        vm.run_scheduled_etf(module, function, args)
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let args = args
            .iter()
            .map(|value| dreamvm_etf::etf_to_dream_unindexed(value).expect("valid fixture input"))
            .collect::<Vec<_>>();
        vm.run_scheduled(module, function, &args)
    }
}

/// Observe an inline integer without exposing a selected execution word.
pub fn small(value: &VmRunValue) -> Option<i64> {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        value.as_portable_small()
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        value.as_int()
    }
}

/// Observe a portable atom's canonical name.
pub fn atom(value: &VmRunValue) -> Option<&str> {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        value.as_portable_atom().map(erly_symbols::Atom::as_str)
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        value.as_atom().map(|atom| atom.atom().as_str())
    }
}

/// Project a returned value to the portable ETF tree used by OTP oracles.
pub fn into_etf(value: VmRunValue) -> erly_etf::Term {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        dreamvm_etf::owned_to_etf(value).expect("returned value has a portable ETF projection")
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        dreamvm_etf::dream_to_etf(&value).expect("returned value has a portable ETF projection")
    }
}

/// Read an ETF integer that fits the ordinary integer tags.
pub fn etf_int(value: &erly_etf::Term) -> Option<i64> {
    match value {
        erly_etf::Term::SmallInteger(value) => Some(i64::from(*value)),
        erly_etf::Term::Integer(value) => Some(i64::from(*value)),
        _ => None,
    }
}

/// Read a proper returned list of ordinary integers.
pub fn int_list(value: VmRunValue) -> Vec<i64> {
    let value = into_etf(value);
    let elements = match &value {
        erly_etf::Term::Nil => return Vec::new(),
        erly_etf::Term::List { elements, tail } if matches!(tail.as_ref(), erly_etf::Term::Nil) => {
            elements
        }
        _ => panic!("expected a proper integer list, got {value:?}"),
    };
    elements
        .iter()
        .map(|element| {
            etf_int(element).unwrap_or_else(|| panic!("expected integer, got {element:?}"))
        })
        .collect()
}
