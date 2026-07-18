#[path = "../../../src/call_arena.rs"]
mod call_arena;

use call_arena::with_call_scope;

fn assert_sync<T: Sync>(_: &T) {}

fn main() {
    with_call_scope::<String, _>(|scope, _| {
        let rooted = scope.root("call owned".to_owned());
        assert_sync(&rooted);
    });
}
