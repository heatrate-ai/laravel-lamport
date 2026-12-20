//! The workbench's routes, under `/api`.

use lamport::http::Record;
use laravel::auth::Authenticate;
use laravel::prelude::*;

use crate::workbench::auth::{Student, Tokens};
use crate::workbench::http;

pub fn api(route: &mut Router) {
    // A guest may define courses and read rosters; `subscribe` asks for a student itself.
    route
        .middleware((Authenticate::via::<Tokens>().optional(), Record::<Student>::new()))
        .group(|route| {
            route.post("/courses", http::define);
            route.post("/courses/{course}/subscriptions", http::subscribe);
            route.get("/courses/{course}/roster", http::roster);
        });
}
