//! `records:*` -- OTP 29's native-record accessors.
//!
//! OTP 29 added typed records as a first-class term (`-record #point{...}`),
//! and `lib/stdlib/src/records.erl` exposes them through eight NIF stubs.
//! DREAM's [`dreamvm_term::NativeRecord`] already carries everything the
//! read-side five need -- module, name, export flag, and the fields in
//! declaration order -- so they are direct answers rather than new state.
//!
//! ## Why these came first
//!
//! Not for their own sake. `io_lib:write_record/4` calls `records:get_module/1`,
//! `records:get_name/1` and `records:get_field_names/1` to render `#Mod:Name{...}`,
//! so with the stubs unimplemented every `~p`, `~w`, `io_lib:write/1` and
//! Elixir `inspect/1` of a native record raised `undefined`.
//!
//! That was not a cosmetic gap. Elixir's ExUnit inspects values when it reports
//! a failure, so a suite containing ONE failing native-record test crashed the
//! Logger formatter (`DEFAULT FORMATTER CRASHED`,
//! `simple_handler_process_dead`) and aborted the whole run -- leaving every
//! later case unrun. It is the single mechanism behind the largest cluster of
//! divergences in DREAM's Elixir conformance tier.
//!
//! ## Module definitions vs instance creation
//!
//! `create/4` and `update/4` are implemented here as stateless BIFs,
//! while `get_definition/2` requires loaded module record definitions and is
//! intercepted in `dreamvm-interp` (with the `badarg` fallback implemented here).
//!
//! OTP source: `lib/stdlib/src/records.erl`, `lib/stdlib/src/io_lib.erl`
//! (`write_record/4`), OTP 29.0.5.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermRefListItem,
};

use dreamvm_term::{
    LexicalTermClass, RegionSetListVisit, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection,
};
use erly_symbols::Atom;

fn selected_failure<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected record call leaves the exception terminal available")
}

fn selected_projection_failure(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn selected_access_failure(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_failure(rejection),
        _ => ExceptionSpec::RustPanic,
    }
}

fn selected_install_failure(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

/// `records:get_module(Record) -> module()`.
/// Invalid records raise `badarg`, as in pinned OTP 29.0.5.

#[dreamvm_bif_macro::bif(module = "records", name = "get_module", arity = 1, cost = 1)]
pub fn bif_records_get_module_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let module = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| record.module().clone())
    }) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_atom(args, module)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get_name(Record) -> atom()`.

#[dreamvm_bif_macro::bif(module = "records", name = "get_name", arity = 1, cost = 1)]
pub fn bif_records_get_name_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| record.name().clone())
    }) {
        Ok(Ok(Some(name))) => name,
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_atom(args, name)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get_field_names(Record) -> [atom()]`.
///
/// Declaration order, which is the order `NativeRecord::fields` preserves and
/// the order `write_record/4` prints.

#[dreamvm_bif_macro::bif(module = "records", name = "get_field_names", arity = 1, cost = 1)]
pub fn bif_records_get_field_names_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let outcome = args.with_term_ref(0, |value| {
        let is_rec = value.with_native_record(|record| {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(record.field_count())
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            for index in 0..record.field_count() {
                let field = record.field_name(index).ok_or(ExceptionSpec::RustPanic)?;
                fields.push(field.clone());
            }
            Ok::<_, ExceptionSpec>(fields)
        });
        match is_rec {
            Ok(Some(Ok(fields))) => Ok(fields),
            Ok(Some(Err(exception))) => Err(selected_failure(call, exception)),
            Ok(None) => Err(call.raise_badrecord(value).unwrap_or_else(|rejection| {
                selected_failure(call, selected_install_failure(rejection))
            })),
            Err(rejection) => Err(selected_failure(
                call,
                selected_projection_failure(rejection),
            )),
        }
    });
    let fields = match outcome {
        Ok(Ok(fields)) => fields,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for field in fields.into_iter().rev() {
            let atom = builder.atom(field)?;
            list = builder.cons(atom, list)?;
        }
        builder.select(list)
    })
    .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:is_exported(Record) -> boolean()`.

#[dreamvm_bif_macro::bif(module = "records", name = "is_exported", arity = 1, cost = 1)]
pub fn bif_records_is_exported_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let outcome = args.with_term_ref(0, |value| {
        match value.with_native_record(|record| record.is_exported()) {
            Ok(Some(exported)) => Ok(exported),
            Ok(None) => Err(call.raise_badrecord(value).unwrap_or_else(|rejection| {
                selected_failure(call, selected_install_failure(rejection))
            })),
            Err(rejection) => Err(selected_failure(
                call,
                selected_projection_failure(rejection),
            )),
        }
    });
    let exported = match outcome {
        Ok(Ok(exported)) => exported,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_bool(args, exported)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get(Key, Record) -> dynamic()`.
///
/// An absent field is `badarg`, matching OTP: `records:get(y, #test:a{x = 1})`
/// raises rather than answering `undefined`.

#[dreamvm_bif_macro::bif(module = "records", name = "get", arity = 2, cost = 1)]
pub fn bif_records_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let terminal = args.with_term_ref_pair(0, 1, |key, record| {
        let Some(field) = key.as_atom()? else {
            return Ok(None);
        };
        record.with_native_record_field(&field, |value| call.return_term(value))
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(rejection)))) => selected_failure(call, selected_install_failure(rejection)),
        Ok(Ok(None)) => selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => selected_failure(call, selected_projection_failure(rejection)),
        Err(rejection) => selected_failure(call, selected_access_failure(rejection)),
    }
}

/// `records:create(Module, RecordName, Fields, Options) -> record()`.
///
/// Takes `Fields` and creates a native record with module `Module` and name `RecordName`.
#[dreamvm_bif_macro::bif(module = "records", name = "create", arity = 4, cost = 1)]
pub fn bif_records_create_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let mod_atom = match args.with_term_ref(0, |m| m.as_atom()) {
        Ok(Ok(Some(atom))) => atom,
        Ok(Ok(None)) => {
            return args
                .with_term_ref(1, |name| {
                    call.raise_badrecord(name).unwrap_or_else(|rejection| {
                        selected_failure(call, selected_install_failure(rejection))
                    })
                })
                .unwrap_or_else(|rejection| {
                    selected_failure(call, selected_access_failure(rejection))
                });
        }
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    let name_atom = match args.with_term_ref(1, |n| match n.as_atom() {
        Ok(Some(atom)) => Ok(atom),
        Ok(None) => Err(call.raise_badrecord(n).unwrap_or_else(|rejection| {
            selected_failure(call, selected_install_failure(rejection))
        })),
        Err(rejection) => Err(selected_failure(
            call,
            selected_projection_failure(rejection),
        )),
    }) {
        Ok(Ok(atom)) => atom,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };

    let is_exported = match args.with_term_ref(3, |opts| {
        match opts.is_map() {
            Ok(false) => {
                return Err(call.raise_badmap(opts).unwrap_or_else(|rejection| {
                    selected_failure(call, selected_install_failure(rejection))
                }));
            }
            Err(rejection) => {
                return Err(selected_failure(
                    call,
                    selected_projection_failure(rejection),
                ));
            }
            Ok(true) => {}
        }
        let class = match opts.class() {
            Ok(class) => class,
            Err(rejection) => {
                return Err(selected_failure(
                    call,
                    selected_projection_failure(rejection),
                ));
            }
        };
        if class != (LexicalTermClass::Map { pairs: 1 }) {
            return Err(selected_failure(call, ExceptionSpec::Badarg));
        }
        let mut is_exp = None;
        let mut malformed = false;
        let visit_res = opts.visit_map_entries(|k, v| {
            let key = match k.as_atom() {
                Ok(Some(a)) => a,
                _ => {
                    malformed = true;
                    return false;
                }
            };
            if key.as_str() != "is_exported" {
                return false;
            }
            let val = match v.as_atom() {
                Ok(Some(a)) => a,
                _ => {
                    malformed = true;
                    return false;
                }
            };
            if val.as_str() == "true" {
                is_exp = Some(true);
                true
            } else if val.as_str() == "false" {
                is_exp = Some(false);
                true
            } else {
                false
            }
        });
        if malformed {
            return Err(selected_failure(call, ExceptionSpec::Badarg));
        }
        match visit_res {
            Ok(Some(_)) if is_exp.is_some() => Ok(is_exp.unwrap()),
            Ok(_) => Err(selected_failure(call, ExceptionSpec::Badarg)),
            Err(rejection) => Err(selected_failure(
                call,
                selected_projection_failure(rejection),
            )),
        }
    }) {
        Ok(Ok(b)) => b,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };

    let parsed_fields = match args.with_term_ref(2, |fields_ref| {
        let mut pairs: Vec<(Atom, dreamvm_bif_traits::NativePinned<'call>)> = Vec::new();
        enum FieldsStep<'call> {
            Continue,
            Badarg,
            Badfield(NativeOutcome<'call>),
            Error(NativeOutcome<'call>),
        }
        let mut step = FieldsStep::Continue;

        let visit_res = fields_ref.visit_list(usize::MAX, |item| {
            let elem = match item {
                TermRefListItem::Element(e) => e,
                TermRefListItem::ImproperTail(_) => {
                    step = FieldsStep::Badarg;
                    return false;
                }
            };
            let arity = match elem.tuple_arity() {
                Ok(Some(2)) => 2,
                Ok(_) => {
                    step = FieldsStep::Badarg;
                    return false;
                }
                Err(rejection) => {
                    step = FieldsStep::Error(selected_failure(
                        call,
                        selected_projection_failure(rejection),
                    ));
                    return false;
                }
            };
            let _ = arity;
            let key_res = elem.with_tuple_element(0, |k| match k.as_atom() {
                Ok(Some(atom)) => Ok(atom),
                Ok(None) => Err(call
                    .raise_badfield(mod_atom.clone(), name_atom.clone(), k)
                    .unwrap_or_else(|rejection| {
                        selected_failure(call, selected_install_failure(rejection))
                    })),
                Err(rejection) => Err(selected_failure(
                    call,
                    selected_projection_failure(rejection),
                )),
            });
            let key = match key_res {
                Ok(Some(Ok(atom))) => atom,
                Ok(Some(Err(outcome))) => {
                    step = FieldsStep::Badfield(outcome);
                    return false;
                }
                Ok(None) | Err(_) => {
                    step = FieldsStep::Badarg;
                    return false;
                }
            };
            let pin_res = elem.with_tuple_element(1, |v| call.pin(v));
            let pin = match pin_res {
                Ok(Some(Ok(pin))) => pin,
                Ok(Some(Err(rejection))) => {
                    step = FieldsStep::Error(selected_failure(
                        call,
                        selected_install_failure(rejection),
                    ));
                    return false;
                }
                Ok(None) | Err(_) => {
                    step = FieldsStep::Badarg;
                    return false;
                }
            };
            pairs.push((key, pin));
            true
        });

        match step {
            FieldsStep::Badarg => return Err(selected_failure(call, ExceptionSpec::Badarg)),
            FieldsStep::Badfield(outcome) | FieldsStep::Error(outcome) => return Err(outcome),
            FieldsStep::Continue => {}
        }
        match visit_res {
            Ok(RegionSetListVisit::Proper { .. }) => {}
            Ok(_) => return Err(selected_failure(call, ExceptionSpec::Badarg)),
            Err(rejection) => {
                return Err(selected_failure(
                    call,
                    selected_projection_failure(rejection),
                ));
            }
        }

        for (i, (field_atom, _)) in pairs.iter().enumerate().skip(1) {
            if pairs[..i].iter().any(|(prev, _)| prev == field_atom) {
                return Err(selected_failure(call, ExceptionSpec::Badarg));
            }
        }
        Ok(pairs)
    }) {
        Ok(Ok(pairs)) => pairs,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };

    let (field_atoms, pins): (Vec<_>, Vec<_>) = parsed_fields.into_iter().unzip();
    let outcome = call.return_built_with_pins(args, &[], &pins, |builder| {
        let mut field_built_pairs = Vec::new();
        field_built_pairs
            .try_reserve_exact(field_atoms.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (i, name) in field_atoms.into_iter().enumerate() {
            let val = builder.pinned(i)?;
            field_built_pairs.push((name, val));
        }
        let record = builder.native_record(mod_atom, name_atom, is_exported, &field_built_pairs)?;
        builder.select(record)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(rejection) => selected_failure(call, selected_install_failure(rejection)),
    }
}

/// `records:update(Src, Module, RecordName, FieldsMap) -> record()`.
///
/// Takes a map `FieldsMap` and updates the values in native record `Src`.
#[dreamvm_bif_macro::bif(module = "records", name = "update", arity = 4, cost = 1)]
pub fn bif_records_update_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let record_info = match args.with_term_ref(0, |src| {
        let is_rec = src.with_native_record(|record| {
            let src_mod = record.module().clone();
            let src_name = record.name().clone();
            let is_exported = record.is_exported();
            let field_count = record.field_count();
            let mut field_names = Vec::new();
            field_names
                .try_reserve_exact(field_count)
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            for i in 0..field_count {
                let name = record.field_name(i).ok_or(ExceptionSpec::RustPanic)?;
                field_names.push(name.clone());
            }
            Ok::<_, ExceptionSpec>((src_mod, src_name, is_exported, field_names))
        });
        match is_rec {
            Ok(Some(Ok(info))) => Ok(info),
            Ok(Some(Err(spec))) => Err(selected_failure(call, spec)),
            Ok(None) => Err(call.raise_badrecord(src).unwrap_or_else(|rejection| {
                selected_failure(call, selected_install_failure(rejection))
            })),
            Err(rejection) => Err(selected_failure(
                call,
                selected_projection_failure(rejection),
            )),
        }
    }) {
        Ok(Ok(info)) => info,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    let (src_mod, src_name, is_exported, field_names) = record_info;

    let name_is_wildcard = match args.with_term_ref(2, |name_ref| match name_ref.as_atom() {
        Ok(Some(atom)) => Ok(atom.as_str() == "_"),
        Ok(None) => Ok(false),
        Err(rejection) => Err(selected_failure(
            call,
            selected_projection_failure(rejection),
        )),
    }) {
        Ok(Ok(b)) => b,
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };

    if !name_is_wildcard {
        let mod_matches = match args.with_term_ref(1, |m| m.as_atom()) {
            Ok(Ok(Some(atom))) => atom == src_mod,
            Ok(Ok(None)) => false,
            Ok(Err(rejection)) => {
                return selected_failure(call, selected_projection_failure(rejection));
            }
            Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
        };
        let name_matches = match args.with_term_ref(2, |n| n.as_atom()) {
            Ok(Ok(Some(atom))) => atom == src_name,
            Ok(Ok(None)) => false,
            Ok(Err(rejection)) => {
                return selected_failure(call, selected_projection_failure(rejection));
            }
            Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
        };
        if !mod_matches || !name_matches {
            return args
                .with_term_ref(2, |name_ref| {
                    call.raise_badrecord(name_ref).unwrap_or_else(|rejection| {
                        selected_failure(call, selected_install_failure(rejection))
                    })
                })
                .unwrap_or_else(|rejection| {
                    selected_failure(call, selected_access_failure(rejection))
                });
        }
    }

    match args.with_term_ref(3, |m| match m.is_map() {
        Ok(true) => Ok(()),
        Ok(false) => Err(call.raise_badmap(m).unwrap_or_else(|rejection| {
            selected_failure(call, selected_install_failure(rejection))
        })),
        Err(rejection) => Err(selected_failure(
            call,
            selected_projection_failure(rejection),
        )),
    }) {
        Ok(Ok(())) => {}
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    }

    let map_class = match args.with_term_ref(3, |m| m.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    if map_class == (LexicalTermClass::Map { pairs: 0 }) {
        return call.return_argument(args, 0).unwrap_or_else(|rejection| {
            selected_failure(call, selected_install_failure(rejection))
        });
    }

    let mut updated_pins: Vec<Option<dreamvm_bif_traits::NativePinned<'call>>> =
        (0..field_names.len()).map(|_| None).collect();

    enum UpdateMapStep<'call> {
        Continue,
        Badfield(NativeOutcome<'call>),
        Error(NativeOutcome<'call>),
    }
    let map_visit_outcome = args.with_term_ref(3, |fields_map| {
        let mut step = UpdateMapStep::Continue;
        let visit_res = fields_map.visit_map_entries(|k_ref, v_ref| {
            let key_atom = match k_ref.as_atom() {
                Ok(Some(a)) => a,
                _ => {
                    step = UpdateMapStep::Badfield(
                        call.raise_badfield(src_mod.clone(), src_name.clone(), k_ref)
                            .unwrap_or_else(|rejection| {
                                selected_failure(call, selected_install_failure(rejection))
                            }),
                    );
                    return false;
                }
            };
            let idx = match field_names.iter().position(|f| f == &key_atom) {
                Some(idx) => idx,
                None => {
                    step = UpdateMapStep::Badfield(
                        call.raise_badfield(src_mod.clone(), src_name.clone(), k_ref)
                            .unwrap_or_else(|rejection| {
                                selected_failure(call, selected_install_failure(rejection))
                            }),
                    );
                    return false;
                }
            };
            let pin = match call.pin(v_ref) {
                Ok(p) => p,
                Err(rejection) => {
                    step = UpdateMapStep::Error(selected_failure(
                        call,
                        selected_install_failure(rejection),
                    ));
                    return false;
                }
            };
            updated_pins[idx] = Some(pin);
            true
        });

        match step {
            UpdateMapStep::Badfield(outcome) | UpdateMapStep::Error(outcome) => {
                return Err(outcome);
            }
            UpdateMapStep::Continue => {}
        }
        match visit_res {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(call.raise_badmap(fields_map).unwrap_or_else(|rejection| {
                selected_failure(call, selected_install_failure(rejection))
            })),
            Err(rejection) => Err(selected_failure(
                call,
                selected_projection_failure(rejection),
            )),
        }
    });

    match map_visit_outcome {
        Ok(Ok(())) => {}
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    }

    let mut final_pins: Vec<dreamvm_bif_traits::NativePinned<'call>> = Vec::new();
    let pins_res = args.with_term_ref(0, |src| {
        for (i, maybe_pin) in updated_pins.into_iter().enumerate() {
            if let Some(pin) = maybe_pin {
                final_pins.push(pin);
            } else {
                let pin = match src.with_native_record_field_at(i, |f_ref| call.pin(f_ref)) {
                    Ok(Some(Ok(p))) => p,
                    Ok(Some(Err(rejection))) => {
                        return Err(selected_failure(call, selected_install_failure(rejection)));
                    }
                    Ok(None) | Err(_) => {
                        return Err(selected_failure(call, ExceptionSpec::RustPanic));
                    }
                };
                final_pins.push(pin);
            }
        }
        Ok(())
    });

    match pins_res {
        Ok(Ok(())) => {}
        Ok(Err(outcome)) => return outcome,
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    }

    let outcome = call.return_built_with_pins(args, &[0], &final_pins, |builder| {
        let source = builder.argument(0)?;
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(field_names.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for index in 0..field_names.len() {
            updates.push((index, builder.pinned(index)?));
        }
        let record = builder.native_record_update(
            source,
            src_mod,
            src_name,
            is_exported,
            field_names.len(),
            &updates,
        )?;
        builder.select(record)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(rejection) => selected_failure(call, selected_install_failure(rejection)),
    }
}

/// `records:get_definition(Module, RecordName) -> {create_options(), [FieldDef]}`.
///
/// Fallback when the interpreter did not intercept module definition state.
#[dreamvm_bif_macro::bif(module = "records", name = "get_definition", arity = 2, cost = 1)]
pub fn bif_records_get_definition_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_failure(call, ExceptionSpec::Badarg)
}
