use rustler::__private::bif_erlang::BifTable;
use rustler::__private::code_server::CodeServer;
use rustler::__private::term::ResourceRef;

fn main() {
    let _ = (
        core::mem::size_of::<BifTable>(),
        core::mem::size_of::<CodeServer>(),
        core::mem::size_of::<ResourceRef>(),
    );
}
