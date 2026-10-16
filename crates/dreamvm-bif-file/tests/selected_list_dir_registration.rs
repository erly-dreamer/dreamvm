//! Canonical selected registrations for the file BIFs hosted by this crate.

use dreamvm_bif_traits::{BifCostModel, BifRegistration, BifVisibility};
use dreamvm_process::SelectedProcessBifRegistration;

/// `(module, function, arity, constant cost)` for every public selected file
/// BIF. Adding a BIF is one row.
const PUBLIC_REGISTRATIONS: &[(&str, &str, u32, u32)] = &[
    ("prim_file", "set_cwd", 1, 1),
    ("prim_file", "delete", 1, 5),
    ("prim_file", "make_dir", 1, 5),
    ("prim_file", "del_dir", 1, 5),
    ("prim_file", "rename", 2, 5),
    ("prim_file", "make_link", 2, 5),
    ("prim_file", "make_symlink", 2, 5),
    ("prim_file", "altname", 1, 1),
    ("prim_file", "read_link", 1, 5),
    ("prim_file", "read_link_all", 1, 5),
    ("prim_file", "read_file", 1, 10),
    ("prim_file", "read_file_info", 1, 5),
    ("prim_file", "read_file_info", 2, 5),
    ("prim_file", "read_link_info", 1, 5),
    ("prim_file", "read_link_info", 2, 5),
    ("erl_prim_loader", "read_file", 1, 10),
    ("erl_prim_loader", "read_file_info", 1, 5),
];

#[test]
fn public_file_bifs_have_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    for (module, function, arity, cost) in PUBLIC_REGISTRATIONS.iter().copied() {
        let registrations: Vec<_> = inventory::iter::<BifRegistration>()
            .filter(|registration| {
                registration.module == module
                    && registration.function == function
                    && registration.arity == arity
            })
            .collect();
        let [registration] = registrations.as_slice() else {
            panic!(
                "expected one selected {module}:{function}/{arity} registration, got {}",
                registrations.len()
            );
        };
        assert_eq!(registration.native_impl, "dreamvm-bif-file");
        assert_eq!(registration.visibility, BifVisibility::Public);
        assert!(
            matches!(registration.cost_model, BifCostModel::Constant(expected) if expected == cost),
            "{module}:{function}/{arity} cost model"
        );
        assert!(
            registration
                .origin
                .ends_with("dreamvm_bif_file::path_selected")
        );
    }
}

/// `(module, function, arity, constant cost)` for the process-scoped BIFs.
const PROCESS_REGISTRATIONS: &[(&str, &str, u32, u32)] = &[
    ("prim_file", "list_dir", 1, 5),
    ("erl_prim_loader", "get_file", 1, 10),
];

#[test]
fn process_file_bifs_have_one_selected_lexical_registration() {
    // Pull the provider rlib into this standalone integration-test binary so
    // its inventory constructor is linked.
    dreamvm_bif_file::set_native_name_encoding(None);
    for (module, function, arity, cost) in PROCESS_REGISTRATIONS.iter().copied() {
        let registrations: Vec<_> = inventory::iter::<SelectedProcessBifRegistration>()
            .filter(|registration| {
                registration.module == module
                    && registration.function == function
                    && registration.arity == arity
            })
            .collect();
        let [registration] = registrations.as_slice() else {
            panic!(
                "expected one selected {module}:{function}/{arity} registration, got {}",
                registrations.len()
            );
        };
        assert_eq!(registration.native_impl, "dreamvm-bif-file");
        assert!(
            matches!(registration.cost_model, BifCostModel::Constant(expected) if expected == cost),
            "{module}:{function}/{arity} cost model"
        );
        assert!(
            registration
                .origin
                .ends_with("dreamvm_bif_file::path_selected")
        );
    }
}
