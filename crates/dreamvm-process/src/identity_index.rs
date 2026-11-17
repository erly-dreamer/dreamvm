//! Private hasher comparison for existing VM-qualified identity indexes.

#[cfg(feature = "identity-index-fxhash")]
type IdentityBuildHasher = std::hash::BuildHasherDefault<rustc_hash::FxHasher>;
#[cfg(not(feature = "identity-index-fxhash"))]
type IdentityBuildHasher = std::collections::hash_map::RandomState;

pub(crate) type IdentityMap<K, V> = std::collections::HashMap<K, V, IdentityBuildHasher>;
pub(crate) type IdentitySet<K> = std::collections::HashSet<K, IdentityBuildHasher>;
