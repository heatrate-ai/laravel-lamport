//! Recompiles when a migration of the tests or the workbench changes: `laravel::db::migrations!`
//! reads its folder at compile time.

fn main() {
    println!("cargo::rerun-if-changed=tests/database/migrations");
    println!("cargo::rerun-if-changed=workbench/database/migrations");
}
