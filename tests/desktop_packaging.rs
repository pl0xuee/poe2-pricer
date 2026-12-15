//! packaging/: every file the PKGBUILDs install from the source tree exists.

use std::path::Path;

fn check(pkgbuild: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join(pkgbuild)).unwrap();
    let sources: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("install -D"))
        .filter_map(|l| l.split_whitespace().nth(2))
        .map(|s| s.trim_matches('"'))
        // Build output, not part of the checkout.
        .filter(|s| !s.starts_with("target/"))
        .collect();
    assert!(sources.contains(&"LICENSE"), "{pkgbuild}: {sources:?}");
    assert!(sources.contains(&"assets/fonts/Cinzel-OFL.txt"), "{pkgbuild}: {sources:?}");
    assert!(sources.contains(&"packaging/poe2-pricer.desktop"), "{pkgbuild}: {sources:?}");
    assert!(sources.contains(&"assets/poe2-pricer.svg"), "{pkgbuild}: {sources:?}");
    for s in sources {
        assert!(root.join(s).is_file(), "{pkgbuild} installs {s}, which is missing from the repository");
    }
}

#[test]
fn release_pkgbuild_installs_only_existing_files() {
    check("packaging/PKGBUILD");
}

#[test]
fn git_pkgbuild_installs_only_existing_files() {
    check("packaging/git/PKGBUILD");
}

#[test]
fn release_pkgbuild_version_matches_cargo() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("packaging/PKGBUILD")).unwrap();
    assert!(text.contains(&format!("pkgver={}\n", env!("CARGO_PKG_VERSION"))));
}

#[test]
fn packaged_desktop_entry_matches_setup() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("packaging/poe2-pricer.desktop")).unwrap();
    assert_eq!(text, poe2_pricer::desktop::setup::desktop_entry("poe2-pricer", false));
}
