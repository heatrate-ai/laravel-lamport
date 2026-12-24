//! The guides the published crate carries: every link in them leads somewhere in the crate, and
//! they ask for the version the manifest has.

use std::fs;
use std::path::{Path, PathBuf};

/// The Markdown files the crate is published with, beside `docs/`.
const AT_THE_ROOT: [&str; 4] = ["README.md", "UPGRADE.md", "CHANGELOG.md", "LICENSE.md"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Returns the Markdown files of the crate, relative to its root.
fn packaged() -> Vec<PathBuf> {
    let guides = fs::read_dir(root().join("docs")).unwrap();
    let mut files: Vec<PathBuf> = guides
        .map(|guide| Path::new("docs").join(guide.unwrap().file_name()))
        .chain(AT_THE_ROOT.map(PathBuf::from))
        .collect();
    files.sort();
    files
}

/// Returns `markdown` without its fenced code blocks, whose brackets are code.
fn prose(markdown: &str) -> String {
    let mut inside = false;
    let lines = markdown.lines().filter(|line| {
        let fence = line.trim_start().starts_with("```");
        inside ^= fence;
        !inside && !fence
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Returns where the links of `markdown` lead: what follows each `](`, up to the `)`.
fn links(markdown: &str) -> Vec<String> {
    let prose = prose(markdown);
    let targets = prose.split("](").skip(1);
    targets
        .filter_map(|rest| rest.split_once(')').map(|(target, _)| target.to_owned()))
        .collect()
}

/// Returns `path` without its `.` and `..` parts.
fn normalized(path: &Path) -> PathBuf {
    let mut parts = Vec::new();
    for part in path.components() {
        match part.as_os_str().to_str().unwrap() {
            "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part.to_owned()),
        }
    }
    parts.iter().collect()
}

#[test]
fn every_link_in_the_crates_markdown_leads_to_a_file_and_a_section_the_crate_holds() {
    let packaged = packaged();
    let mut dead = Vec::new();
    for file in &packaged {
        let markdown = fs::read_to_string(root().join(file)).unwrap();
        for link in links(&markdown) {
            if link.contains("://") || link.starts_with("mailto:") {
                continue;
            }
            let (path, section) = link
                .split_once('#')
                .map_or((link.as_str(), None), |(path, section)| (path, Some(section)));
            let target = if path.is_empty() {
                file.clone()
            } else {
                normalized(&file.parent().unwrap().join(path))
            };
            let held = packaged.contains(&target);
            let anchored = held
                && section.is_none_or(|section| {
                    let target = fs::read_to_string(root().join(&target)).unwrap();
                    target.contains(&format!(r#"<a name="{section}"></a>"#))
                });
            if !anchored {
                dead.push(format!("{}: {link}", file.display()));
            }
        }
    }

    assert_eq!(
        dead,
        Vec::<String>::new(),
        "links that lead out of the crate, or nowhere"
    );
    assert!(packaged.len() > 12, "{packaged:?}");
}

#[test]
fn the_manifest_packages_every_file_the_links_are_checked_in() {
    let manifest = fs::read_to_string(root().join("Cargo.toml")).unwrap();
    let include = manifest.lines().find(|line| line.starts_with("include = ")).unwrap();

    for held in AT_THE_ROOT
        .map(|file| format!(r#""/{file}""#))
        .iter()
        .chain([&r#""/docs""#.to_owned()])
    {
        assert!(include.contains(held.as_str()), "{held} is not in: {include}");
    }
}

/// Returns the features docs.rs documents the crate with, as `--features` takes them.
fn documented_features() -> String {
    let manifest = fs::read_to_string(root().join("Cargo.toml")).unwrap();
    let (_, metadata) = manifest.split_once("[package.metadata.docs.rs]\nfeatures = [").unwrap();
    let (features, _) = metadata.split_once(']').unwrap();
    features.replace(['"', ' '], "")
}

#[test]
fn the_gate_and_ci_document_with_the_features_docs_rs_builds() {
    let features = documented_features();
    assert_eq!(features.split(',').count(), 4, "{features}");

    for file in ["CLAUDE.md", ".github/workflows/ci.yml"] {
        let gate = fs::read_to_string(root().join(file)).unwrap();
        let documents = format!("cargo doc --locked --no-deps --features {features}\n");
        assert!(gate.contains(&documents), "{file} lacks: {documents}");
    }
}

#[test]
fn a_release_builds_the_line_that_only_docs_rs_compiles() {
    let library = fs::read_to_string(root().join("src/lib.rs")).unwrap();
    assert!(
        library.contains("#![cfg_attr(docsrs, feature(doc_cfg))]"),
        "src/lib.rs doesn't ask docs.rs to show which feature an item needs"
    );

    let release = fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();
    let documents = format!(
        "cargo +nightly doc --locked --no-deps --features {}\n        env:\n          RUSTDOCFLAGS: --cfg docsrs\n",
        documented_features()
    );
    assert!(release.contains(&documents), "the release workflow lacks: {documents}");
}

#[test]
fn the_readme_and_the_installation_guide_ask_for_the_minor_version_of_the_manifest() {
    let (minor, _) = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap();
    let asked = format!(r#"version = "{minor}""#);

    for file in ["README.md", "docs/installation.md"] {
        let markdown = fs::read_to_string(root().join(file)).unwrap();
        let lines: Vec<&str> = markdown
            .lines()
            .filter(|line| line.starts_with("laravel-lamport = "))
            .collect();

        assert!(!lines.is_empty(), "{file} has no dependency line");
        for line in lines {
            assert!(
                line.contains(&asked),
                "{file} asks for another version than {minor}: {line}"
            );
        }
    }
}
