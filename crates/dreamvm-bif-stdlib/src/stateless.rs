//! Registration of stateless BIFs that need no VM state beyond their arguments.

/// Registers `$module:$name/$arity` backed by the native `$implementation`
/// (`CoreBifEnv`, `&[BifVal]` -> `BifRet`) and declares `$entry`, the retained
/// entry point that a link anchor lists.
macro_rules! stateless_bif {
    ($entry:ident, $implementation:path, $module:literal, $name:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut ::dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            $implementation(env, args)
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
                reentrant: None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($entry)),
            }
        }
    };
}
