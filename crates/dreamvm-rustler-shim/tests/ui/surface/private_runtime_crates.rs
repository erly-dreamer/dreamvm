use rustler::__private::bif_traits::LocalPidDomain;
use rustler::__private::bif_erlang::{BifTable, ExportRegistry};
use rustler::__private::bif_erlang::dirty_rustler_vm::bind;
use rustler::__private::code_server::CodeServer;
use rustler::__private::nif::{DecodeRef, TermBuilder};
use rustler::__private::resources::{
    NativeResourceArc, NativeResourceRegistration, with_loaded_resource_call,
};
use rustler::__private::term::ResourceRef;
use rustler::__private::with_process_env;

fn main() {
    let _ = (
        core::mem::size_of::<LocalPidDomain>(),
        core::mem::size_of::<CodeServer>(),
        core::mem::size_of::<TermBuilder>(),
        core::mem::size_of::<NativeResourceArc>(),
        core::mem::size_of::<ResourceRef>(),
    );
}
