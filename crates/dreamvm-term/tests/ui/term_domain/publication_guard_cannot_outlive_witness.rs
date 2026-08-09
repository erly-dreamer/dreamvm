use dreamvm_term::TermPublicationGuard;

fn outlive_witness<'lease>(
    guard: TermPublicationGuard<'lease, '_>,
) -> TermPublicationGuard<'lease, 'static> {
    guard
}

fn main() {}
