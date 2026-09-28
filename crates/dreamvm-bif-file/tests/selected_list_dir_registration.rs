//! Canonical selected process registration for `prim_file:list_dir/1`.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_bif_traits::{BifCostModel, BifVisibility};
use dreamvm_process::SelectedProcessBifRegistration;

#[test]
fn prim_file_list_dir_has_one_lexical_process_registration() {
    // Pull the provider rlib into this standalone integration-test binary so
    // its inventory constructor is linked.
    dreamvm_bif_file::set_native_name_encoding(None);
    let registrations: Vec<_> = inventory::iter::<SelectedProcessBifRegistration>()
        .filter(|registration| {
            registration.module == "prim_file"
                && registration.function == "list_dir"
                && registration.arity == 1
        })
        .collect();

    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected prim_file:list_dir/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn prim_file_set_cwd_has_one_public_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "prim_file"
                && registration.function == "set_cwd"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected prim_file:set_cwd/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(registration.cost_model, BifCostModel::Constant(1)));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn prim_file_one_path_mutations_have_selected_lexical_registrations() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    for function in ["delete", "make_dir", "del_dir"] {
        let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
            .filter(|registration| {
                registration.module == "prim_file"
                    && registration.function == function
                    && registration.arity == 1
            })
            .collect();
        let [registration] = registrations.as_slice() else {
            panic!(
                "expected one selected prim_file:{function}/1 registration, got {}",
                registrations.len()
            );
        };
        assert_eq!(registration.native_impl, "dreamvm-bif-file");
        assert_eq!(registration.visibility, BifVisibility::Public);
        assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
        assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
    }
}

#[test]
fn prim_file_two_path_mutations_have_selected_lexical_registrations() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    for function in ["rename", "make_link", "make_symlink"] {
        let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
            .filter(|registration| {
                registration.module == "prim_file"
                    && registration.function == function
                    && registration.arity == 2
            })
            .collect();
        let [registration] = registrations.as_slice() else {
            panic!(
                "expected one selected prim_file:{function}/2 registration, got {}",
                registrations.len()
            );
        };
        assert_eq!(registration.native_impl, "dreamvm-bif-file");
        assert_eq!(registration.visibility, BifVisibility::Public);
        assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
        assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
    }
}

#[test]
fn prim_file_altname_has_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "prim_file"
                && registration.function == "altname"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected prim_file:altname/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(registration.cost_model, BifCostModel::Constant(1)));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn prim_file_read_link_forms_have_selected_lexical_registrations() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    for function in ["read_link", "read_link_all"] {
        let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
            .filter(|registration| {
                registration.module == "prim_file"
                    && registration.function == function
                    && registration.arity == 1
            })
            .collect();
        let [registration] = registrations.as_slice() else {
            panic!(
                "expected one selected prim_file:{function}/1 registration, got {}",
                registrations.len()
            );
        };
        assert_eq!(registration.native_impl, "dreamvm-bif-file");
        assert_eq!(registration.visibility, BifVisibility::Public);
        assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
        assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
    }
}

#[test]
fn prim_file_read_file_has_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "prim_file"
                && registration.function == "read_file"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected prim_file:read_file/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(
        registration.cost_model,
        BifCostModel::Constant(10)
    ));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn erl_prim_loader_read_file_has_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "erl_prim_loader"
                && registration.function == "read_file"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected erl_prim_loader:read_file/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(
        registration.cost_model,
        BifCostModel::Constant(10)
    ));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn erl_prim_loader_get_file_has_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "erl_prim_loader"
                && registration.function == "get_file"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected erl_prim_loader:get_file/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(
        registration.cost_model,
        BifCostModel::Constant(10)
    ));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn erl_prim_loader_read_file_info_has_one_selected_lexical_registration() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .filter(|registration| {
            registration.module == "erl_prim_loader"
                && registration.function == "read_file_info"
                && registration.arity == 1
        })
        .collect();
    let [registration] = registrations.as_slice() else {
        panic!(
            "expected one selected erl_prim_loader:read_file_info/1 registration, got {}",
            registrations.len()
        );
    };
    assert_eq!(registration.native_impl, "dreamvm-bif-file");
    assert_eq!(registration.visibility, BifVisibility::Public);
    assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
    assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
}

#[test]
fn prim_file_metadata_forms_have_selected_lexical_registrations() {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    for function in ["read_file_info", "read_link_info"] {
        for arity in [1, 2] {
            let registrations: Vec<_> = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
                .filter(|registration| {
                    registration.module == "prim_file"
                        && registration.function == function
                        && registration.arity == arity
                })
                .collect();
            let [registration] = registrations.as_slice() else {
                panic!(
                    "expected one selected prim_file:{function}/{arity} registration, got {}",
                    registrations.len()
                );
            };
            assert_eq!(registration.native_impl, "dreamvm-bif-file");
            assert_eq!(registration.visibility, BifVisibility::Public);
            assert!(matches!(registration.cost_model, BifCostModel::Constant(5)));
            assert!(registration.origin.ends_with("dreamvm_bif_file::selected"));
        }
    }
}
