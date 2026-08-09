use dreamvm_term::RegionSetB4ObservationScope;

fn escape(
    scope: RegionSetB4ObservationScope<'_>,
) -> RegionSetB4ObservationScope<'static> {
    scope
}

fn main() {}
