#[dreamvm_bif_macro::bif(
    module = "private_process_visibility_probe",
    name = "run",
    arity = 0,
    wants_process = true,
    visibility = "private_nif"
)]
fn private_process_probe<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_atom(args, Atom::known("ok"))
        .expect("probe result installs")
}
