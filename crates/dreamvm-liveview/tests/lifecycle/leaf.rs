//! Builds leaf crates the way `dreamvm dev` does and loads them.

use std::path::{Path, PathBuf};

use dreamvm_host_runtime::dev_reload::{
    DevCrateReloadReport, DevReloadError, DevReloadRegistry, build_dev_leaf_cdylib,
    parse_leaf_manifest,
};

pub struct Leaves {
    root: PathBuf,
    registry: DevReloadRegistry,
}

impl Leaves {
    pub fn new(scratch: &Path) -> Self {
        Self {
            root: Path::new(env!("CARGO_TARGET_TMPDIR")).join("liveview-leaves"),
            registry: DevReloadRegistry::new(scratch.join("generations")),
        }
    }

    /// Writes, builds, and loads the crate `name`.
    pub fn load(
        &self,
        name: &str,
        files: &[(&str, &str)],
    ) -> Result<DevCrateReloadReport, DevReloadError> {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let dir = self.root.join("native").join(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let manifest = dir.join("Cargo.toml");
        // The builder adds this host's own runtime features.
        let text = format!(
            "[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ndreamvm = {{ path = {:?}, default-features = false }}\n\
             dreamvm-liveview = {{ path = {:?} }}\n",
            crates.join("dreamvm"),
            crates.join("dreamvm-liveview"),
        );
        std::fs::write(&manifest, text).unwrap();
        for (file, source) in files {
            std::fs::write(dir.join("src").join(file), source).unwrap();
        }
        let leaf = parse_leaf_manifest(&manifest).unwrap().unwrap();
        let cdylib = build_dev_leaf_cdylib(
            &leaf,
            crates,
            &self.root.join("work"),
            &self.root.join("target"),
        )
        .unwrap();
        self.registry.load_crate_generation(name, &cdylib)
    }
}
