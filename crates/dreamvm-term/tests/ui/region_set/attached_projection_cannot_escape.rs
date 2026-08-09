use dreamvm_term::AttachedProjection;

fn escape<'owner>(projection: AttachedProjection<'owner>) -> AttachedProjection<'static> {
    projection
}

fn main() {}
