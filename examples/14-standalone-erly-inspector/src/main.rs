//! Walkthrough: inspecting a `.beam` file and an ETF payload in plain Rust.
//!
//! `main` audits `fixtures/inventory.beam` (or a `.beam` path given on the
//! command line) and runs Steps 1 to 3. The tests at the bottom check the
//! results against values reported by Erlang/OTP's own `beam_lib`.

#![forbid(unsafe_code)]

mod beam_audit;

use beam_audit::{ModuleAudit, audit_module, encode_report, report_term};
use erly_beam::BeamError;
use erly_etf::{DecodeError, Term, decode_with_prefix, term_to_i64};

/// Compiled from `fixtures/inventory.erl` with `erlc +deterministic`.
const INVENTORY_BEAM: &[u8] = include_bytes!("../fixtures/inventory.beam");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let beam = match std::env::args_os().nth(1) {
        Some(path) => std::fs::read(path)?,
        None => INVENTORY_BEAM.to_vec(),
    };
    let audit = step_1_inspect_module(&beam)?;
    step_2_round_trip_report(&audit)?;
    step_3_reject_truncated_input(&beam, &encode_report(&audit));
    Ok(())
}

// Step 1: check the file header, then read the module name, exports,
// imports, and MD5 digest straight from the chunks.
fn step_1_inspect_module(beam: &[u8]) -> Result<ModuleAudit, BeamError> {
    println!("Step 1: looks like a BEAM file: {}", erly_beam::probe(beam));
    let audit = audit_module(beam)?;
    let exports: Vec<String> = audit
        .exports
        .iter()
        .map(|(f, a)| format!("{f}/{a}"))
        .collect();
    let imports: Vec<String> = audit
        .imports
        .iter()
        .map(|(m, f, a)| format!("{m}:{f}/{a}"))
        .collect();
    let md5: String = audit.md5.iter().map(|byte| format!("{byte:02x}")).collect();
    println!(
        "Step 1: module {} ({} bytes), md5 {md5}",
        audit.module, audit.size_bytes
    );
    println!("Step 1: exports {}", exports.join(", "));
    println!("Step 1: imports {}", imports.join(", "));
    Ok(audit)
}

// Step 2: encode the audit as `term_to_binary/1` bytes and decode them back.
// The size is read with `term_to_i64`, which accepts every integer encoding.
fn step_2_round_trip_report(audit: &ModuleAudit) -> Result<i64, DecodeError> {
    let bytes = encode_report(audit);
    let decoded = decode_with_prefix(&bytes)?;
    let Term::Tuple(fields) = &decoded else {
        unreachable!("the report is a tuple");
    };
    let size = term_to_i64(&fields[2]).expect("the size field is an integer");
    println!(
        "Step 2: {} ETF bytes, decoded equal to the original: {}, size field {size} ({:?})",
        bytes.len(),
        decoded == report_term(audit),
        fields[2]
    );
    Ok(size)
}

// Step 3: cut both inputs short. Each parser returns a typed error value
// instead of panicking or reading past the end.
fn step_3_reject_truncated_input(beam: &[u8], etf: &[u8]) -> (BeamError, DecodeError) {
    let beam_error = audit_module(&beam[..40]).expect_err("40 bytes is not a whole .beam file");
    let etf_error = decode_with_prefix(&etf[..etf.len() - 3]).expect_err("the report is cut short");
    println!("Step 3: truncated .beam -> {beam_error}");
    println!("Step 3: truncated ETF -> {etf_error}");
    (beam_error, etf_error)
}

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;

    use super::*;

    fn atom(name: &str) -> Atom {
        Atom::known(name)
    }

    #[test]
    fn inventory_module_matches_what_beam_lib_reports() -> Result<(), Box<dyn std::error::Error>> {
        let audit = step_1_inspect_module(INVENTORY_BEAM)?;
        assert_eq!(audit.module, atom("inventory"));
        // `beam_lib:chunks("inventory.beam", [exports])`
        let exports = [
            ("available", 2),
            ("module_info", 0),
            ("module_info", 1),
            ("new", 0),
            ("reserve", 3),
        ];
        assert_eq!(audit.exports, exports.map(|(f, a)| (atom(f), a)));
        // `beam_lib:chunks("inventory.beam", [imports])`
        let imports = [
            ("erlang", "-", 2),
            ("erlang", "error", 1),
            ("erlang", "get_module_info", 1),
            ("erlang", "get_module_info", 2),
            ("lists", "sum", 1),
            ("maps", "to_list", 1),
        ];
        assert_eq!(
            audit.imports,
            imports.map(|(m, f, a)| (atom(m), atom(f), a))
        );
        // `beam_lib:md5("inventory.beam")`
        let md5: String = audit.md5.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(md5, "679cc70559d6d270fe30f4965c0f7bc5");
        Ok(())
    }

    #[test]
    fn report_round_trips_and_reads_any_integer_encoding() -> Result<(), Box<dyn std::error::Error>>
    {
        let audit = audit_module(INVENTORY_BEAM)?;
        assert_eq!(
            step_2_round_trip_report(&audit)?,
            INVENTORY_BEAM.len() as i64
        );
        // `term_to_binary/1` of the same report, written by Erlang/OTP.
        let from_otp: &[u8] = include_bytes!("../fixtures/inventory_audit.etf");
        assert_eq!(encode_report(&audit), from_otp);
        assert_eq!(decode_with_prefix(from_otp)?, report_term(&audit));
        Ok(())
    }

    #[test]
    fn truncated_inputs_are_typed_errors() {
        let audit = audit_module(INVENTORY_BEAM).expect("fixture parses");
        let (beam_error, etf_error) =
            step_3_reject_truncated_input(INVENTORY_BEAM, &encode_report(&audit));
        assert!(
            matches!(
                beam_error,
                BeamError::BadFormSize { .. } | BeamError::Truncated { .. }
            ),
            "{beam_error:?}"
        );
        assert_eq!(etf_error, DecodeError::Truncated);
    }
}
