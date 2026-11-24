//! Property tests: arbitrary bytes never panic for any of the
//! four sans-io per-file parsers. The directory walker is not
//! property-tested because its inputs are filesystem paths, not
//! bytes; its panic-safety is exercised via the per-file
//! parsers (which it composes) plus the unit tests.

use erly_storage::mnesia::{parse_dcd, parse_dcl, parse_disc_only, parse_schema};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_schema_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_schema(&bytes);
    }

    #[test]
    fn parse_dcd_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_dcd(&bytes);
    }

    #[test]
    fn parse_dcl_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_dcl(&bytes);
    }

    #[test]
    fn parse_disc_only_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_disc_only(&bytes);
    }
}
