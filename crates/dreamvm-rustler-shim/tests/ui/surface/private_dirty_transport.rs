use rustler::types::{CaughtDispatch as TypesCaughtDispatch, OwnedTerm as TypesOwnedTerm};
use rustler::{CaughtDispatch, OwnedTerm};

fn main() {
    let _ = core::mem::size_of::<CaughtDispatch>();
    let _ = core::mem::size_of::<OwnedTerm>();
    let _ = core::mem::size_of::<TypesCaughtDispatch>();
    let _ = core::mem::size_of::<TypesOwnedTerm>();
}
