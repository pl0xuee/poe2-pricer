//! packaging/: every file the PKGBUILD installs from the source tree exists.

use std::path::Path;

#[test]
fn pkgbuild_installs_only_existing_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let pkgbuild = std::fs::read_to_string(root.join("packaging/PKGBUILD")).unwrap();
    let sources: Vec<&str> = pkgbuild
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("install -D"))
        .filter_map(|l| l.split_whitespace().nth(2))
        .map(|s| s.trim_matches('"'))
        // Build output, not part of the checkout.
        .filter(|s| !s.starts_with("target/"))
        .collect();
    assert!(sources.contains(&"LICENSE"), "{sources:?}");
    for s in sources {
        assert!(root.join(s).is_file(), "PKGBUILD installs {s}, which is missing from the repository");
    }
}
