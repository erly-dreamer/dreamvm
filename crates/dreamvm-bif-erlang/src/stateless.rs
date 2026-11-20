//! Registration of stateless BIFs that need no VM state beyond their arguments.

/// Registers `$module:$name/$arity` backed by the compat-v1 stateless function
/// `$implementation` and declares `$entry`, the retained entry point that a
/// link anchor lists.
macro_rules! stateless_bif {
    ($entry:ident, $implementation:path, $module:literal, $name:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut ::dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            ::dreamvm_core_bif::compat_v1_shim::dispatch_v1_as_core_bif(
                env,
                args,
                ::dreamvm_core_bif::compat_v1_shim::CompatV1BifKind::Stateless($implementation),
                None,
            )
        }

        ::inventory::submit! {
            ::dreamvm_core_bif::registry::CoreBifRegistration {
                module: $module,
                function: $name,
                arity: $arity,
                base_cost: 1,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $entry,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($entry)),
            }
        }
    };
}
