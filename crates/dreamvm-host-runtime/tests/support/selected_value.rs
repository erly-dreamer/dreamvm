//! Semantic observations for `dreamvm` integration tests over [`dreamvm_host_runtime::core_vm::VmIsolate`].

#![allow(dead_code)]

use dreamvm_host_runtime::core_vm::{ExecOutcome, IsolateBootError, VmIsolate};
use erly_etf::Term as EtfTerm;

/// Value returned by a completed scheduled BEAM entry.
pub type VmRunValue = EtfTerm;

fn i64_to_etf(v: i64) -> EtfTerm {
    if let Ok(u) = u8::try_from(v) {
        EtfTerm::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(v) {
        EtfTerm::Integer(i)
    } else {
        let sign = if v < 0 {
            erly_etf::Sign::Negative
        } else {
            erly_etf::Sign::Positive
        };
        let mag = v.unsigned_abs();
        let mut digits = mag.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        EtfTerm::BigInt(erly_etf::BigInt { sign, digits })
    }
}

/// Run a zero-or-more-arg ETF entry and unwrap a normal return value.
pub fn run_etf(
    vm: &mut VmIsolate,
    module: &str,
    function: &str,
    args: &[EtfTerm],
) -> Result<VmRunValue, String> {
    match vm.run_scheduled_etf(module, function, args) {
        Ok(ExecOutcome::Value(val)) => Ok(val),
        Ok(ExecOutcome::Halted(code)) => Err(format!("halted({code})")),
        Ok(ExecOutcome::Exception { class, reason }) => Err(format!("{class}:{reason:?}")),
        Err(err) => Err(err.to_string()),
    }
}

/// Run an entry with `i64` arguments through [`VmIsolate::run_scheduled_etf`].
pub fn run_i64(
    vm: &mut VmIsolate,
    module: &str,
    function: &str,
    args: &[i64],
) -> Result<VmRunValue, String> {
    let etf_args: Vec<EtfTerm> = args.iter().copied().map(i64_to_etf).collect();
    run_etf(vm, module, function, &etf_args)
}

/// Identity conversion for callers expecting an [`erly_etf::Term`].
pub fn into_etf(value: VmRunValue) -> EtfTerm {
    value
}

/// Observe a small integer.
pub fn small(value: &VmRunValue) -> Option<i64> {
    etf_int(value)
}

/// Observe an atom's canonical name.
pub fn atom(value: &VmRunValue) -> Option<&str> {
    match value {
        EtfTerm::Atom(a) => Some(a.as_str()),
        _ => None,
    }
}

/// Read an ETF integer that fits `i64`.
pub fn etf_int(value: &EtfTerm) -> Option<i64> {
    match value {
        EtfTerm::SmallInteger(v) => Some(i64::from(*v)),
        EtfTerm::Integer(v) => Some(i64::from(*v)),
        _ => None,
    }
}

/// Read a proper returned list of ordinary integers.
pub fn int_list(value: VmRunValue) -> Vec<i64> {
    let elements = match &value {
        EtfTerm::Nil => return Vec::new(),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
        _ => panic!("expected a proper integer list, got {value:?}"),
    };
    elements
        .iter()
        .map(|element| {
            etf_int(element).unwrap_or_else(|| panic!("expected integer, got {element:?}"))
        })
        .collect()
}

/// Helper to load raw `.beam` bytes without repeating a separate label argument.
pub fn load_beam(vm: &mut VmIsolate, bytes: &[u8]) -> Result<String, IsolateBootError> {
    vm.load_bytes(bytes, "<beam>")
}
