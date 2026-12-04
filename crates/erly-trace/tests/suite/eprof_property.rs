//! Property tests for `erly_trace::eprof::parse`.
//!
//! Goal: confirm `parse` does not panic on arbitrary string input.
//! Either an `Ok(EprofAnalysis)` or a typed `EprofError` is acceptable.
//! A panic is not.

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// `parse` never panics on arbitrary string input.
    #[test]
    fn parse_never_panics_on_arbitrary_string(s in ".*") {
        let _ = erly_trace::eprof::parse(&s);
    }

    /// `parse` accepts a well-formed eprof-shaped report with generated
    /// numeric columns, including a detail row. Every generated column
    /// is a valid number, so the result must be `Ok` and carry the row.
    #[test]
    fn parse_accepts_generated_eprof_report(
        pid_num in 0u32..100000,
        pct in 0.0f64..100.0,
        calls in 0u64..1000000,
        time in 0u64..1000000,
    ) {
        let s = format!(
            "\n****** Process <0.{pid_num}.0>    -- {pct:.2} % of profiled time *** \n\
             FUNCTION  CALLS  %  TIME  [uS / CALLS]\n\
             --------  -----  -------  ----  [----------]\n\
             lists:sum/2  {calls}  {pct:.2}  {time}  [0.00]\n\
             --------  -----  -------  ----  [----------]\n\
             Total:  {calls}  100.00%  {time}  [0.00]\n"
        );
        let analysis = erly_trace::eprof::parse(&s).expect("generated report must parse");
        assert_eq!(analysis.processes().len(), 1);
        let rows = analysis.processes()[0].rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].calls, calls);
        assert_eq!(rows[0].time_us, time);
    }
}
