//! The script that publishes a release: its order, what it skips, and when it waits.
//!
//! The script runs here against stand-ins for Cargo, curl, and sleep, since a real run can't be
//! taken back.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Answers `pkgid` with the package's version, and logs a `publish` of the crate named last.
/// A crate with a `refuse-` file fails once, with the file as Cargo's error.
const CARGO: &str = r#"#!/bin/sh
case "$1" in
pkgid) echo "path+file:///stand-in#laravel-lamport@$STAND_IN_VERSION" ;;
publish)
    for argument; do crate=$argument; done
    echo "publish $crate" >> "$STAND_INS/log"
    if [ -f "$STAND_INS/refuse-$crate" ]; then
        cat "$STAND_INS/refuse-$crate" >&2
        rm "$STAND_INS/refuse-$crate"
        exit 101
    fi
    ;;
esac
"#;

/// Answers for the crate the address ends with: its `index-` file and 200, or 404.
const CURL: &str = r#"#!/bin/sh
while [ $# -gt 1 ]; do
    [ "$1" = "--output" ] && output=$2
    shift
done
crate=${1##*/}
if [ -f "$STAND_INS/index-$crate" ]; then
    cp "$STAND_INS/index-$crate" "$output"
    printf 200
else
    printf 404
fi
"#;

/// Logs how long the script meant to wait, and doesn't.
const SLEEP: &str = r#"#!/bin/sh
echo "sleep $1" >> "$STAND_INS/log"
"#;

/// What crates.io answers once an account has published five new crates.
const LIMITED: &str = "error: failed to publish laravel-lamport v0.1.0 to registry at https://crates.io\n\n\
    Caused by:\n  the remote server responded with an error (status 429 Too Many Requests): You have \
    published too many new crates in a short period of time. Please try again after Thu, 24 Dec 2026 \
    10:10:00 GMT and see https://crates.io/docs/rate-limits to learn more.\n";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A folder of stand-ins that comes first on the script's `PATH`.
struct StandIns {
    folder: PathBuf,
}

impl StandIns {
    fn new(test: &str) -> Self {
        let folder = env::temp_dir().join(format!("lamport-release-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();

        for (program, body) in [("cargo", CARGO), ("curl", CURL), ("sleep", SLEEP)] {
            let path = folder.join(program);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { folder }
    }

    /// Has the index list the crate at the package's version, after an older one.
    fn lists(&self, name: &str) {
        let listing =
            format!("{{\"name\":\"{name}\",\"vers\":\"0.0.1\"}}\n{{\"name\":\"{name}\",\"vers\":\"{VERSION}\"}}\n");
        fs::write(self.folder.join(format!("index-{name}")), listing).unwrap();
    }

    /// Has the next publish of the crate fail with `error`.
    fn refuses(&self, name: &str, error: &str) {
        fs::write(self.folder.join(format!("refuse-{name}")), error).unwrap();
    }

    fn script(&self) -> Command {
        let path = format!("{}:{}", self.folder.display(), env::var("PATH").unwrap());
        let mut script = Command::new("bash");
        script
            .arg(root().join(".github/scripts/publish.sh"))
            .current_dir(root())
            .env("PATH", path)
            .env("STAND_INS", &self.folder)
            .env("STAND_IN_VERSION", VERSION)
            .env("LAMPORT_PUBLISH_WAIT", "7")
            .env("LAMPORT_INDEX_WAIT", "3")
            .env("CARGO_REGISTRY_TOKEN", "a-stand-in");
        script
    }

    fn publish(&self) -> Output {
        self.script().output().unwrap()
    }

    /// Returns what the stand-ins were asked for, in order: `publish <crate>` and `sleep <seconds>`.
    fn log(&self) -> Vec<String> {
        let log = fs::read_to_string(self.folder.join("log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }

    fn published(&self) -> Vec<String> {
        let log = self.log();
        log.iter()
            .filter_map(|line| line.strip_prefix("publish "))
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for StandIns {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Returns each crate of the workspace with the workspace's crates it needs to build.
fn workspace() -> Vec<(String, Vec<String>)> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let metadata = Command::new(cargo)
        .args(["metadata", "--no-deps", "--offline", "--format-version", "1"])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        metadata.status.success(),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    let metadata: Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    let names: BTreeSet<&str> = packages
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();

    let needs = |package: &Value| {
        let dependencies = package["dependencies"].as_array().unwrap();
        dependencies
            .iter()
            .filter(|dependency| dependency["kind"].is_null())
            .filter_map(|dependency| dependency["name"].as_str())
            .filter(|name| names.contains(name))
            .map(str::to_owned)
            .collect()
    };
    packages
        .iter()
        .map(|package| (package["name"].as_str().unwrap().to_owned(), needs(package)))
        .collect()
}

fn explained(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn it_publishes_every_crate_of_the_workspace_after_the_crates_it_needs() {
    let stand_ins = StandIns::new("order");

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    let published = stand_ins.published();
    let workspace = workspace();
    assert_eq!(published.len(), 6, "{published:?}");
    for (name, needs) in &workspace {
        let place = published.iter().position(|published| published == name);
        let place = place.unwrap_or_else(|| panic!("{name} was not published: {published:?}"));
        for needed in needs {
            let before = published.iter().position(|published| published == needed).unwrap();
            assert!(before < place, "{name} was published before {needed}: {published:?}");
        }
    }
    assert_eq!(
        workspace.len(),
        published.len(),
        "a crate was published twice: {published:?}"
    );
}

#[test]
fn it_skips_the_crates_crates_io_already_has_at_the_version() {
    let stand_ins = StandIns::new("skips");
    stand_ins.lists("laravel-lamport-core");
    stand_ins.lists("laravel-lamport-macros");

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    assert_eq!(
        stand_ins.published(),
        [
            "laravel-lamport-store",
            "laravel-lamport-commands",
            "laravel-lamport-processors",
            "laravel-lamport"
        ]
    );
}

#[test]
fn it_publishes_a_crate_the_index_has_only_at_another_version() {
    let stand_ins = StandIns::new("another-version");
    let older = "{\"name\":\"laravel-lamport-core\",\"vers\":\"0.0.1\"}\n";
    fs::write(stand_ins.folder.join("index-laravel-lamport-core"), older).unwrap();

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    assert_eq!(
        stand_ins.published().first().map(String::as_str),
        Some("laravel-lamport-core")
    );
}

#[test]
fn it_waits_and_tries_again_when_crates_io_limits_new_crates() {
    let stand_ins = StandIns::new("limited");
    stand_ins.refuses("laravel-lamport", LIMITED);

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    let log = stand_ins.log();
    assert_eq!(
        log[log.len() - 3..],
        ["publish laravel-lamport", "sleep 7", "publish laravel-lamport"],
        "{log:?}"
    );
}

#[test]
fn it_waits_for_the_index_to_list_a_crate_it_has_just_published() {
    let stand_ins = StandIns::new("index");
    let missing = "error: no matching package named `laravel-lamport-core` found\n";
    stand_ins.refuses("laravel-lamport-store", missing);

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    assert_eq!(
        stand_ins.log()[2..5],
        [
            "publish laravel-lamport-store",
            "sleep 3",
            "publish laravel-lamport-store"
        ]
    );
    assert_eq!(stand_ins.published().len(), 7);
}

#[test]
fn it_goes_on_when_cargo_says_the_index_already_has_the_crate() {
    let stand_ins = StandIns::new("exists");
    let exists = "error: crate laravel-lamport-macros@0.1.0 already exists on crates.io index\n";
    stand_ins.refuses("laravel-lamport-macros", exists);

    let output = stand_ins.publish();

    assert!(output.status.success(), "{}", explained(&output));
    assert_eq!(stand_ins.published().len(), 6);
    assert!(
        !stand_ins.log().iter().any(|line| line.starts_with("sleep")),
        "{:?}",
        stand_ins.log()
    );
}

#[test]
fn it_stops_at_a_publish_that_fails_for_another_reason() {
    let stand_ins = StandIns::new("stops");
    stand_ins.refuses(
        "laravel-lamport-store",
        "error: the remote server responded with an error\n",
    );

    let output = stand_ins.publish();

    assert!(!output.status.success(), "{}", explained(&output));
    assert_eq!(
        stand_ins.log(),
        [
            "publish laravel-lamport-core",
            "publish laravel-lamport-macros",
            "publish laravel-lamport-store"
        ]
    );
}

#[test]
fn it_publishes_nothing_without_a_token() {
    let stand_ins = StandIns::new("token");

    let output = stand_ins.script().env_remove("CARGO_REGISTRY_TOKEN").output().unwrap();

    assert!(!output.status.success(), "{}", explained(&output));
    assert!(
        explained(&output).contains("CARGO_REGISTRY_TOKEN"),
        "{}",
        explained(&output)
    );
    assert_eq!(stand_ins.log(), Vec::<String>::new());
}

#[test]
fn the_workflow_runs_the_script_and_only_for_a_pushed_release_branch() {
    let workflow = fs::read_to_string(root().join(".github/workflows/release.yml")).unwrap();

    assert!(workflow.contains("bash .github/scripts/publish.sh"), "{workflow}");
    // A run started by hand is a rehearsal, and the tag's job runs only after this one.
    assert!(
        workflow.contains("needs: [check, gate, docs]\n    if: github.event_name == 'push'\n"),
        "{workflow}"
    );
    assert!(Path::new(&root().join(".github/scripts/publish.sh")).exists());
}
