//! The workbench's routes, under `/api`.

use laravel::prelude::*;

use crate::workbench::http;

pub fn api(route: &mut Router) {
    route.post("/courses", http::define);
    route.post("/courses/{course}/subscriptions", http::subscribe);
    route.get("/courses/{course}/roster", http::roster);
}
