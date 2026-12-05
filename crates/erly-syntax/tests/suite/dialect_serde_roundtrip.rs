//! Serde round-trip tests for `Dialect`.
//!
//! Only compiled when the `serde` feature is enabled. Verifies that `Dialect`
//! serializes as a lowercase string and deserializes back to the same
//! variant. The wire form matches `Display` output exactly; `FromStr`
//! accepts strictly more (any capitalisation), so only the canonical
//! lowercase spelling is asserted here.

#[cfg(feature = "serde")]
mod serde_tests {
    use erly_syntax::dialect::Dialect;

    #[test]
    fn erlang_serde_roundtrip() {
        let json = serde_json::to_string(&Dialect::Erlang).unwrap();
        assert_eq!(json, "\"erlang\"");
        let back: Dialect = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Dialect::Erlang);
    }

    #[test]
    fn elixir_serde_roundtrip() {
        let json = serde_json::to_string(&Dialect::Elixir).unwrap();
        assert_eq!(json, "\"elixir\"");
        let back: Dialect = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Dialect::Elixir);
    }

    #[test]
    fn gleam_serde_roundtrip() {
        let json = serde_json::to_string(&Dialect::Gleam).unwrap();
        assert_eq!(json, "\"gleam\"");
        let back: Dialect = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Dialect::Gleam);
    }

    #[test]
    fn deserialize_unknown_dialect_fails() {
        let result: Result<Dialect, _> = serde_json::from_str("\"haskell\"");
        assert!(
            result.is_err(),
            "expected deserialize failure for unknown dialect"
        );
    }

    #[test]
    fn dialect_in_struct_roundtrip() {
        #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
        struct Config {
            dialect: Dialect,
        }
        let c = Config {
            dialect: Dialect::Elixir,
        };
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(json, r#"{"dialect":"elixir"}"#);
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
    }
}
