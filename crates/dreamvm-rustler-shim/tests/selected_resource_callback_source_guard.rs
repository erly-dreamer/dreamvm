//! Source guards for the selected Rustler resource-callback arena.

fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("guard start remains present");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end remains present");
    &tail[..end]
}

#[test]
fn selected_callback_terms_cannot_fall_back_to_the_legacy_arena() {
    let rustler = include_str!("../src/lib.rs");
    let from_raw = section(rustler, "fn from_raw(", "fn from_selected(");
    assert!(from_raw.contains("CallTermBackend::Legacy"));
    assert!(from_raw.contains("selected Rustler calls must not root owning RawTerm values"));

    let decode = section(
        rustler,
        "pub fn binary_to_term(self",
        "pub unsafe fn binary_to_term_trusted",
    );
    assert!(decode.contains("CallTermBackend::Selected"));
    assert!(decode.contains("decode_external_term_selected"));
    assert!(decode.contains("Term::from_selected"));

    let callback = section(rustler, "fn run_resource_down<", "pub fn run_init_callback");
    assert!(callback.contains("CallTermBackend::Selected"));
    assert!(callback.contains("process_caller: false"));
    assert!(callback.contains("with_resource_callback_context"));
}

#[test]
fn selected_callback_publication_builds_only_after_scheduler_admission() {
    let scheduler = include_str!("../../dreamvm-sched/src/beam.rs");
    let publication = section(
        scheduler,
        "fn nif_send_selected(",
        "struct SchedulerRustlerDirtyProcessQueries",
    );
    let route = publication
        .find("prepare_resident_delivery_route")
        .expect("destination route is admitted");
    let source = publication
        .find("SelectedEncodeSource::from_owned")
        .expect("callback document becomes the selected source");
    let seal = publication.find(".seal()").expect("source is sealed once");
    let build = publication
        .find("build_off_vm_owned_plan_recoverable")
        .expect("sealed source is built once");
    assert!(route < source && source < seal && seal < build);
    assert!(publication.contains("prepare_user_message_recover"));
    assert!(publication.contains("commit_prepared_resident_signal_delivery"));
    assert!(publication.contains("Ok(published) => published"));
    assert!(publication.contains("Err(incident)"));
    assert!(publication.contains("retire_panic_contained(incident)"));
    assert!(publication.contains("true"));
    assert!(!publication.contains("unwrap_or(false)"));
    assert!(!publication.contains("OffHeapTerm"));
    assert!(!publication.contains("Term::from_raw"));
}

#[test]
fn selected_callback_semantics_are_canonical_without_resource_byte_clones() {
    let document = include_str!("../../dreamvm-bif-traits/src/nif_load_term.rs");
    let semantics = section(
        document,
        "enum NifCallSemanticRef",
        "impl core::fmt::Debug for NifCallTermDocument",
    );
    assert!(semantics.contains("canonical_map_pairs"));
    assert!(semantics.contains("compare_float_bits"));
    assert!(semantics.contains("NifCallTermDocument::NativeResourceBinary(lease)"));
    assert!(semantics.contains("bytes: lease.as_slice()"));
    assert!(!semantics.contains("lease.as_slice().to_vec"));

    let selected = include_str!("../../dreamvm-nif/src/selected.rs");
    let materialize = section(
        selected,
        "enum NifCallBuildSource",
        "/// One move-only destination-owned selected encoding.",
    );
    assert!(materialize.contains("NifCallBuildWork::Visit"));
    assert!(materialize.contains("context.canonical_map("));
    assert!(!materialize.contains("destination_ordered_map"));
    assert!(!materialize.contains("encode_nif_call_term(context, field"));

    let etf = include_str!("../../dreamvm-bif-erlang/src/term_to_binary.rs");
    let conversion = section(etf, "fn build_nif_call_document(", "#[cfg(test)]");
    let new_fun = section(
        conversion,
        "erly_etf::Term::NewFun",
        "let document = Arc::new(NifLoadTermDocument::from_bounded_visit(parts))",
    );
    assert!(new_fun.contains("identity_domain.classify_pid(fun.pid.clone(), None)"));
    assert!(new_fun.contains("identity_domain.mint_pid(0, 0)"));
}

#[test]
fn selected_message_commit_contains_postcommit_wake_incidents_without_replay() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let commit = section(
        process,
        "fn commit_selected_resident_message(",
        "/// Publish one allocation-complete selected port exit.",
    );
    let routed = &commit[commit
        .find("SelectedOwnerExitWake::Routed { home, batch } => {")
        .expect("routed Message commit arm remains explicit")..];
    let message = routed
        .find("message_commit.commit()")
        .expect("message publication remains explicit");
    let wake = routed
        .find("wake_commit.commit()")
        .expect("routed wake publication remains explicit");
    let finish = routed
        .find(
            "contain_selected_routed_wake_incident(owner, outbox.finish_prepared_routed_wake(home));",
        )
        .expect("routed wake completion contains a postcommit callback incident");
    assert!(message < wake && wake < finish);
    assert!(routed[finish..].contains("Ok(true)"));
    assert!(!routed.contains("finish_prepared_routed_wake(home)?"));
}

#[test]
fn selected_rustler_codecs_keep_boolean_atom_and_bigint_values_selected() {
    let rustler = include_str!("../src/lib.rs");
    let equality = section(
        rustler,
        "impl PartialEq<Term<'_>> for Atom",
        "/// Rustler's `atoms!` macro",
    );
    assert!(equality.contains("other.selected()"));
    assert!(equality.contains("selected.atom()"));

    let codec = include_str!("../src/codec.rs");
    let boolean = section(
        codec,
        "impl Encoder for bool",
        "impl<'a> Decoder<'a> for bool",
    );
    assert!(boolean.contains("erly_symbols::Atom::known"));
    assert!(boolean.contains("RawTerm::atom"));
    assert!(boolean.contains("SelectedCallTerm::Atom"));
    assert!(!boolean.contains(".encode(env)"));
    assert!(!boolean.contains("intern_atom"));

    let atom = section(
        codec,
        "impl Encoder for Atom",
        "impl<'a> Decoder<'a> for Atom",
    );
    assert!(atom.contains("intern_atom_identity"));
    assert!(!atom.contains("self.as_str().as_bytes()"));

    let bigint = section(codec, "impl Encoder for BigInt", "#[cfg(test)]\nmod tests");
    assert!(bigint.contains("CallTermBackend::Selected"));
    assert!(bigint.contains("SelectedCallTerm::Integer"));
    assert!(bigint.contains("selected.integer_value()"));
}

#[test]
fn selected_callback_resource_binary_retains_one_lease_without_copying() {
    let resource = include_str!("../src/resource.rs");
    let make_binary = section(resource, "pub fn make_binary", "fn from_term");
    assert!(make_binary.contains("compat_binary_lease_from_selector"));
    assert!(make_binary.contains("NativeResourceBinary"));

    let storage = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");
    let builder = section(
        storage,
        "pub fn native_resource_binary(",
        "pub fn active_writable_binary(",
    );
    assert!(builder.contains("BinaryStorage::native_resource(lease)"));
    assert!(builder.contains("TermBuildBinaryPayload::Leased"));
    assert!(!builder.contains("to_vec"));
    assert!(!builder.contains("copy_from_slice"));
}
