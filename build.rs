//! Recompiles when a test migration changes: `laravel::db::migrations!` reads the folder at
//! compile time.

fn main() {
    println!("cargo::rerun-if-changed=tests/database/migrations");
}
