//! `cargo xtask check-feature-skew` -- compile the feature compositions a real
//! consumer requests and that workspace unification never produces.
//!
//! ## The defect class
//!
//! Several crates carry a feature of the SAME NAME and forward it down their
//! dependency edges -- `test-observability` reaches six crates that way.
//! Nothing makes a crate's own copy of such a feature track its dependency's.
//! When a shared item's SHAPE depends on the dependency's copy while its caller
//! is written against the caller's own, the two can disagree, and the
//! disagreement is a hard compile error in whichever crate sits between them.
//!
//! `ResidentCallbacks::new` did exactly that: it grew two arguments under
//! `dreamvm-process/test-observability`, and `dreamvm-sched` supplied them
//! under `dreamvm-sched/test-observability`. Different features, no link
//! between them.
//!
//! ## Why every other check is blind to it
//!
//! `cargo clippy --workspace --all-targets` and `cargo build --workspace`
//! UNIFY features: the union of every member's requests is applied to every
//! crate, so both copies are always on together or off together and the skew
//! literally cannot arise. That is structural, not an oversight -- no check
//! that unifies can ever see this class. Only a build with a deliberately
//! skewed feature set can.
//!
//! ## Why these compositions and not a matrix
//!
//! Enumerating every crate/feature/dependency triple would be a large matrix
//! of configurations nobody builds. This check compiles only divergences a
//! SHIPPED consumer manifest actually asks for, which today means the AOT link
//! probe generated in `dreamvm-cli/src/build_cmd.rs`. That probe pins
//! `dreamvm-jit-cranelift` with `test-observability` and `dreamvm-sched` with
//! `unsafe-jit` alone, so observability reaches `dreamvm-interp` and
//! `dreamvm-process` while `dreamvm-sched`'s own copy stays off. It skews
//! exactly two crates -- `dreamvm-sched` and `dreamvm-cli` -- and the second is
//! already compiled verbatim by the probe test itself, minutes into preflight.
//! Compiling the first here is what moves the discovery to `just gate`.
//!
//! Add a composition when a consumer starts requesting a new divergence, not
//! when a new same-named feature appears.

use std::process::Command;
use std::time::Instant;

/// One crate compiled while a dependency's same-named feature is on and its own
/// is off.
struct SkewedComposition {
    /// The crate that sits between the two copies of the feature.
    package: &'static str,
    /// Dependency features a real consumer turns on above `package`.
    features: &'static str,
    /// The consumer manifest that asks for this exact divergence.
    consumer: &'static str,
}

const SKEWED_COMPOSITIONS: &[SkewedComposition] = &[SkewedComposition {
    package: "dreamvm-sched",
    features: "dreamvm-interp/test-observability",
    consumer: "the AOT link probe written by `dreamvm-cli/src/build_cmd.rs`, \
               which takes dreamvm-jit-cranelift with `test-observability` and \
               dreamvm-sched with `unsafe-jit` alone",
}];

/// Compile every recorded skewed composition.
pub(crate) fn cmd_check_feature_skew() -> Result<(), String> {
    for composition in SKEWED_COMPOSITIONS {
        let start = Instant::now();
        eprintln!(
            "check-feature-skew: cargo check -p {} --features {} ...",
            composition.package, composition.features
        );
        let status = Command::new("cargo")
            .args([
                "check",
                "-p",
                composition.package,
                "--features",
                composition.features,
            ])
            .status()
            .map_err(|error| {
                format!(
                    "failed to spawn cargo for {} with {}: {error}",
                    composition.package, composition.features
                )
            })?;
        if !status.success() {
            return Err(format!(
                "{} does not compile with `{}` while its own copy of that feature is off.\n\
                 This composition is real: {}.\n\
                 A workspace-wide build cannot reproduce it, because unification turns \
                 both copies on together.\n\
                 Fix the shared item so its shape does not depend on a consumer's feature \
                 set, rather than gating the caller on the caller's own copy.",
                composition.package, composition.features, composition.consumer
            ));
        }
        eprintln!(
            "check-feature-skew: {} ok ({:.1}s)",
            composition.package,
            start.elapsed().as_secs_f32()
        );
    }

    eprintln!(
        "check-feature-skew: ok ({} skewed composition(s) compile)",
        SKEWED_COMPOSITIONS.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SKEWED_COMPOSITIONS;

    /// Each recorded composition must name a dependency's feature, not the
    /// package's own.
    ///
    /// `--features test-observability` on `dreamvm-sched` turns on the very
    /// copy the skew requires to be OFF, so it would compile the unified
    /// configuration every other stage already covers and prove nothing.
    #[test]
    fn every_composition_skews_a_dependency_rather_than_the_package_itself() {
        for composition in SKEWED_COMPOSITIONS {
            for feature in composition.features.split(',') {
                let (dependency, _) = feature.split_once('/').unwrap_or_else(|| {
                    panic!(
                        "`{feature}` on {} is the package's own feature; \
                         a skew needs a `dependency/feature` request",
                        composition.package
                    )
                });
                assert_ne!(
                    dependency, composition.package,
                    "`{feature}` re-enables {}'s own copy, which is the configuration \
                     the composition exists to exclude",
                    composition.package
                );
            }
            assert!(
                !composition.consumer.is_empty(),
                "{} must name the consumer manifest that requests its divergence",
                composition.package
            );
        }
    }
}
