use std::ops::Deref;

use dreamvm_process::{ProcessTable, ResidentOps};

fn require_raw_table_deref<T: Deref<Target = ProcessTable>>() {}

fn main() {
    require_raw_table_deref::<ResidentOps<'static, 'static>>();
}
