//! The workbench's routes, under `/api`.

use lamport::http::Record;
use laravel::auth::Authenticate;
use laravel::prelude::*;

use crate::workbench::auth::{Student, Tokens};
use crate::workbench::http;

pub fn api(route: &mut Router) {
    // A guest may define courses and read rosters; `subscribe` and `history` ask for a student
    // themselves.
    route
        .middleware((
            Authenticate::via::<Tokens>().optional(),
            Record::<Student>::new().or_anonymous(),
        ))
        .group(|route| {
            route.post("/courses", http::define);
            route.post("/courses/{course}/subscriptions", http::subscribe);
            route.get("/courses/{course}/roster", http::roster);
            route.get("/courses/{course}/history", http::history);
        });
}
