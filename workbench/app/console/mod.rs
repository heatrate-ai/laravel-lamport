//! The workbench's own commands, for trying it by hand.
#![expect(
    clippy::missing_errors_doc,
    reason = "a command's doc comment is its `--help` text, which an `# Errors` section doesn't belong in"
)]

pub mod load;
pub mod measure;
pub mod race;
pub mod start;
