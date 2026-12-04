//! Consolidated live-OTP subprocess tests for `erly-storage`.

#[cfg(feature = "ets")]
mod ets_gold {
    use std::path::PathBuf;
    use std::process::Command;

    use erly_etf::Term;
    use erly_storage::ets::{EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, encode_snapshot};
    use erly_symbols::Atom;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn header_no_trailer(name: &str, kind: EtsKind) -> EtsHeader {
        EtsHeader {
            name: atom(name),
            kind,
            protection: EtsProtection::Protected,
            named_table: false,
            keypos: 1,
            size: 0,
            major_version: 1,
            minor_version: 0,
            extended_info: Vec::new(),
            extras: Vec::new(),
        }
    }

    fn obj(key: u8, val: &str) -> Term {
        Term::Tuple(vec![Term::SmallInteger(key), Term::Atom(atom(val))])
    }

    fn which_escript() -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        let has_escript = std::env::split_paths(&path)
            .map(|p| p.join("escript"))
            .any(|p| p.is_file());
        let has_mise = std::env::split_paths(&path)
            .map(|p| p.join("mise"))
            .find(|p| p.is_file());
        has_escript.then_some(has_mise).flatten()
    }

    /// GOLD differential test: erly writes a `.ets`, OTP `ets:file2tab/2`
    /// (with `{verify, true}`) reads it back.
    #[test]
    fn gold_otp_file2tab_reads_erly_written_snapshot() {
        if which_escript().is_none() {
            eprintln!("skipping GOLD test: escript not found on PATH");
            return;
        }

        let mut header = header_no_trailer("erly_gold_table", EtsKind::Set);
        header.named_table = true;
        header.size = 3;
        header.extended_info = vec![EtsExtendedInfo::ObjectCount, EtsExtendedInfo::Md5Sum];
        let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];
        let bytes = encode_snapshot(&header, objects).expect("valid snapshot");

        // Named temp files: dropped (and deleted) when each value goes
        // out of scope, including on early test failure, so no setup
        // or launch error can leak either file.
        let mut snapshot = tempfile::Builder::new()
            .prefix("erly_gold_")
            .suffix(".ets")
            .tempfile()
            .expect("create temp .ets");
        std::io::Write::write_all(&mut snapshot, &bytes).expect("write temp .ets");

        let script = r#"
main([File]) ->
    {ok, Tab} = ets:file2tab(File, [{verify, true}]),
    Rows = lists:sort(ets:tab2list(Tab)),
    io:format("~p~n", [Rows]),
    halt(0).
"#;
        let mut escript = tempfile::Builder::new()
            .prefix("erly_gold_")
            .suffix(".escript")
            .tempfile()
            .expect("create temp escript");
        std::io::Write::write_all(&mut escript, script.as_bytes()).expect("write escript");

        let out = Command::new("mise")
            .args(["exec", "--", "escript"])
            .arg(escript.path())
            .arg(snapshot.path())
            .output()
            .expect("run escript via mise");

        assert!(
            out.status.success(),
            "ets:file2tab/2 verify on erly-written file failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let stdout = String::from_utf8_lossy(&out.stdout);
        let printed = stdout.trim();
        assert_eq!(
            printed, "[{1,alpha},{2,beta},{3,gamma}]",
            "OTP file2tab must recover exactly the objects erly wrote (got {printed:?})"
        );
    }
}
