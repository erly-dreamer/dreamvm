// F5 (tribunal, promoted from spikes/type-skeleton at B3) -- a borrowed view
// crossing a thread boundary. 02's law: the only term shape that may cross
// threads is the detached owner. TermRef<'a> is !Send; asserting Send on it
// must fail. (assert_send isolates the Send bound; a raw thread::spawn would
// also trip 'static, muddying which law fired.)

use dreamvm_nif::TermRef;
use dreamvm_term::Term;

fn assert_send<T: Send>(_t: T) {}

fn leak_view(t: &Term) {
    let view: TermRef<'_> = TermRef::new(t);
    assert_send(view); // ERROR: TermRef<'_> is !Send
}

fn main() {}
