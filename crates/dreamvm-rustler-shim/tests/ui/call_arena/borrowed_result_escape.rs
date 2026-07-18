#[path = "../../../src/call_arena.rs"]
mod call_arena;

use call_arena::with_call_scope;

fn main() {
    let _escaped = with_call_scope::<String, _>(|scope, _| {
        let rooted = scope.root("call owned".to_owned());
        rooted.get().as_str()
    });
}
