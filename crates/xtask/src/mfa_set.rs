use std::collections::{HashMap, HashSet};

/// An owned MFA set with allocation-free borrowed lookups.
#[derive(Debug, Default)]
pub(crate) struct MfaSet {
    modules: HashMap<String, HashMap<String, HashSet<u32>>>,
}

impl MfaSet {
    pub(crate) fn insert(
        &mut self,
        module: impl Into<String>,
        function: impl Into<String>,
        arity: u32,
    ) -> bool {
        self.modules
            .entry(module.into())
            .or_default()
            .entry(function.into())
            .or_default()
            .insert(arity)
    }

    pub(crate) fn contains(&self, module: &str, function: &str, arity: u32) -> bool {
        self.modules
            .get(module)
            .and_then(|functions| functions.get(function))
            .is_some_and(|arities| arities.contains(&arity))
    }
}

impl<M, F> FromIterator<(M, F, u32)> for MfaSet
where
    M: Into<String>,
    F: Into<String>,
{
    fn from_iter<T: IntoIterator<Item = (M, F, u32)>>(iter: T) -> Self {
        let mut set = Self::default();
        for (module, function, arity) in iter {
            set.insert(module, function, arity);
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::MfaSet;

    #[test]
    fn borrowed_lookup_finds_only_exact_mfas() {
        let set = [("erlang".to_string(), "self".to_string(), 0)]
            .into_iter()
            .collect::<MfaSet>();

        assert!(set.contains("erlang", "self", 0));
        assert!(!set.contains("erlang", "self", 1));
        assert!(!set.contains("erlang", "spawn", 0));
    }
}
