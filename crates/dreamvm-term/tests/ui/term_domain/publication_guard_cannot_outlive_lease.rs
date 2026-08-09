use dreamvm_term::TermPublicationGuard;

fn outlive_lease<'target>(
    guard: TermPublicationGuard<'_, 'target>,
) -> TermPublicationGuard<'static, 'target> {
    guard
}

fn main() {}
