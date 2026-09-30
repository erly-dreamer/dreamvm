//! Selected ETS native-leaf classification.
//!
//! Runtime scalar operations use their canonical selected BIF providers.
//! Code mutation is owned by the scheduler code service.

/// The ETS native leaves use the process-owned selected ETS holder.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ets_operation(
    func_name: &str,
    arity: u32,
) -> Option<(crate::ResidentEtsOperation, &'static str)> {
    match (func_name, arity) {
        ("ets_raw_first", 1) => Some((crate::ResidentEtsOperation::RawFirst, "ets_raw_first")),
        ("ets_raw_next", 2) => Some((crate::ResidentEtsOperation::RawNext, "ets_raw_next")),
        ("ets_super_user", 1) => Some((crate::ResidentEtsOperation::SuperUser, "ets_super_user")),
        ("ets_lookup_binary_info", 2) => Some((
            crate::ResidentEtsOperation::LookupBinaryInfo,
            "ets_lookup_binary_info",
        )),
        _ => None,
    }
}
