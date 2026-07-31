//! Cookie oracle (erly-cookie::read_from_path vs OTP auth.erl)
//!
//! Cookie validation is filesystem-shaped: permissions live on the inode,
//! not in the content. The xtask creates a temp file per input with the
//! declared content_hex + mode, passes the resulting paths to the probe,
//! and collects one outcome verdict per file.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const COOKIE_PROBE_REL: &str = "oracles/cookie/probe.erl";
const COOKIE_INPUTS_REL: &str = "oracles/cookie/inputs.toml";
const COOKIE_ORACLE_REL: &str = "../erly-cookie/tests/fixtures/cookie_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CookieInput {
    description: String,
    content_hex: String,
    /// File mode as a Unix permission triple (octal-as-decimal, e.g.
    /// 384 == 0o600). TOML has no native octal literal so we keep
    /// the decimal form.
    mode: u32,
}

#[derive(Serialize, Deserialize)]
struct CookieEntry {
    description: String,
    content_hex: String,
    mode: u32,
    /// Verdict from the OTP probe: one of `ok`, `not_regular_file`,
    /// `bad_perms`, `empty`, `bad_chars`, `io`.
    outcome: &'static str,
    /// For `ok` outcomes, the validated body bytes (hex). Absent
    /// otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    body_hex: Option<String>,
    /// For non-`ok` outcomes, the verdict's parameter (e.g. the
    /// non-regular-file type name, the IO reason atom). Absent for
    /// outcomes without a parameter (`bad_perms`, `empty`, `bad_chars`).
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

fn cookie_hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err(format!("hex string has odd length: {s:?}"));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char)
            .to_digit(16)
            .ok_or_else(|| format!("non-hex char {:?}", bytes[i] as char))?;
        let lo = (bytes[i + 1] as char)
            .to_digit(16)
            .ok_or_else(|| format!("non-hex char {:?}", bytes[i + 1] as char))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn parse_cookie_outcome(
    line: &str,
) -> Result<(&'static str, Option<String>, Option<String>), String> {
    if let Some(hex) = line.strip_prefix("ok:") {
        Ok(("ok", Some(hex.to_string()), None))
    } else if let Some(detail) = line.strip_prefix("error:not_regular_file:") {
        Ok(("not_regular_file", None, Some(detail.to_string())))
    } else if line == "error:bad_perms" {
        Ok(("bad_perms", None, None))
    } else if line == "error:empty" {
        Ok(("empty", None, None))
    } else if line == "error:bad_chars" {
        Ok(("bad_chars", None, None))
    } else if let Some(detail) = line.strip_prefix("error:io:") {
        Ok(("io", None, Some(detail.to_string())))
    } else {
        Err(format!("unrecognised probe outcome line: {line:?}"))
    }
}

pub fn gen_cookie_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(COOKIE_PROBE_REL);
    let output = dir.join(COOKIE_ORACLE_REL);
    let inputs: Vec<CookieInput> = load_inputs(&dir.join(COOKIE_INPUTS_REL))?;

    // Stage each input into a temp file with the declared mode. We
    // create a single temp dir for the whole run and place inputs as
    // `cookie_<index>` -- ordering is preserved through the rest of
    // the pipeline.
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let mut paths: Vec<PathBuf> = Vec::with_capacity(inputs.len());
    for (i, input) in inputs.iter().enumerate() {
        let bytes = cookie_hex_decode(&input.content_hex)
            .map_err(|e| format!("input {:?}: {e}", input.description))?;
        let path = tmpdir.path().join(format!("cookie_{i:03}"));
        {
            let mut f = fs::File::create(&path)
                .map_err(|e| format!("create temp cookie {:?}: {e}", path))?;
            f.write_all(&bytes)
                .map_err(|e| format!("write temp cookie {:?}: {e}", path))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(input.mode))
                .map_err(|e| format!("set mode on {:?}: {e}", path))?;
        }
        paths.push(path);
    }

    let stdin_lines: Vec<String> = paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CookieEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| {
            let (outcome, body_hex, detail) = parse_cookie_outcome(line)?;
            Ok(CookieEntry {
                description: input.description.clone(),
                content_hex: input.content_hex.clone(),
                mode: input.mode,
                outcome,
                body_hex,
                detail,
            })
        })
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# cookie_oracle.toml -- committed differential oracle for erly-cookie\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cookie-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cookie/probe.erl (verbatim copy of\n\
         #              auth.erl's check_attributes + check_cookie + check_cookie1)\n\
         # Inputs:      crates/xtask/oracles/cookie/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the cookie scenario\n\
         #   content_hex -- hex bytes written to the probe's temp cookie file\n\
         #   mode        -- Unix permission triple (octal-as-decimal)\n\
         #   outcome     -- one of: ok | not_regular_file | bad_perms | empty | bad_chars | io\n\
         #   body_hex    -- present on `ok`: validated body bytes (hex)\n\
         #   detail      -- present on `not_regular_file` / `io`: parameter atom\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} cookie oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CookieInput;

    #[test]
    fn cookie_input_rejects_unknown_field() {
        let toml = "description = \"t\"\ncontent_hex = \"AABB\"\nmode = 384\ntypo = 1\n";
        let result: Result<CookieInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "CookieInput must reject unknown field");
    }
}
