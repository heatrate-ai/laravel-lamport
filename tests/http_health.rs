//! The workbench's health route: up once Lamport's provider has let the application boot.

use laravel::testing::prelude::*;

use crate::workbench;

#[tokio::test]
async fn the_workbench_is_up() {
    let app = workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .create();

    app.get("/up").await.assert_ok();
}
