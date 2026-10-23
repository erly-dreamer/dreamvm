use dreamvm_process::{ProcessTable, ResidentCallbacks, ResidentOps};

fn escape<'context>(
    table: &'context mut ProcessTable,
    callbacks: &'context ResidentCallbacks<ProcessTable>,
) -> &'context mut ResidentOps<'context, 'context> {
    ResidentOps::with_callbacks(table, callbacks, None, |residents| residents)
}

fn main() {}
