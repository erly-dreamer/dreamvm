use rustler::__private::bif_traits::LocalPidDomain;
use rustler::__private::code_server::CodeServer;
use rustler::__private::nif::TermBuilder;
use rustler::__private::resources::NativeResourceArc;
use rustler::__private::term::ResourceRef;

fn main() {
    let _ = (
        core::mem::size_of::<LocalPidDomain>(),
        core::mem::size_of::<CodeServer>(),
        core::mem::size_of::<TermBuilder>(),
        core::mem::size_of::<NativeResourceArc>(),
        core::mem::size_of::<ResourceRef>(),
    );
}
