//! `lamport::http::Record` and `lamport::actor`: who a request is made by.

use std::future::ready;

use lamport::http::Record;
use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
use laravel::context;
use laravel::hash::PasswordHash;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// A user whose id is a number.
#[derive(Clone)]
struct User(u64);

impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        self.0
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// A user whose id is text.
#[derive(Clone)]
struct Member(String);

impl Authenticatable for Member {
    type Id = String;

    fn auth_id(&self) -> String {
        self.0.clone()
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// Finds the user whose id is the request's bearer token.
struct Tokens;

impl RequestGuard for Tokens {
    type User = User;

    fn user(&self, request: &mut Request) -> impl Future<Output = laravel::Result<Option<User>>> {
        ready(Ok(request
            .bearer_token()
            .and_then(|token| token.parse().ok())
            .map(User)))
    }
}

/// Finds the member whose id is the request's bearer token.
struct MemberTokens;

impl RequestGuard for MemberTokens {
    type User = Member;

    fn user(&self, request: &mut Request) -> impl Future<Output = laravel::Result<Option<Member>>> {
        ready(Ok(request.bearer_token().map(|token| Member(token.to_owned()))))
    }
}

/// Answers with what Lamport knows of the request, and with the values its log lines carry.
async fn seen() -> Json<Value> {
    Json(json!({
        "actor": lamport::actor().map(|actor| actor.to_string()),
        "correlation": context::get_hidden::<String>("lamport.correlation"),
        "logged": context::all(),
    }))
}

/// Returns an application with routes that record their sender, and one that does not.
fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|app| {
            app.instance(Tokens).instance(MemberTokens);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/recorded", seen).middleware((
                    Authenticate::via::<Tokens>().optional(),
                    Record::<User>::new().or_anonymous(),
                ));
                route
                    .get("/users", seen)
                    .middleware((Authenticate::via::<Tokens>().optional(), Record::<User>::new()));
                route.get("/open", seen).middleware(lamport::http::Anonymous);
                route
                    .get("/members", seen)
                    .middleware((Authenticate::via::<MemberTokens>(), Record::<Member>::new()));
                route
                    .get("/unrecorded", seen)
                    .middleware(Authenticate::via::<Tokens>().optional());
                route
                    .get("/misordered", seen)
                    .middleware((Record::<User>::new(), Authenticate::via::<Tokens>()));
            });
        })
        .create()
}

#[laravel::test(app = app)]
async fn the_actor_is_the_user_the_guard_found(app: Application) {
    app.get("/api/recorded")
        .header("authorization", "Bearer 7")
        .await
        .assert_ok()
        .assert_json_path("actor", "7");
    app.get("/api/members")
        .header("authorization", "Bearer 01JF3Z")
        .await
        .assert_ok()
        .assert_json_path("actor", "01JF3Z");
}

#[laravel::test(app = app)]
async fn the_actor_is_the_user_a_test_acts_as(app: Application) {
    app.get("/api/recorded")
        .acting_as(&User(7))
        .await
        .assert_ok()
        .assert_json_path("actor", "7");
}

#[laravel::test(app = app)]
async fn a_guest_who_may_pass_is_anonymous(app: Application) {
    app.get("/api/recorded")
        .await
        .assert_ok()
        .assert_json_path("actor", Value::Null);
}

/// On a route for users, no user means the guard did not run before the middleware.
#[laravel::test(app = app)]
async fn a_request_without_a_user_fails_unless_guests_may_pass(app: Application) {
    app.get("/api/users").await.assert_status(500);
    app.get("/api/users")
        .header("authorization", "Bearer 7")
        .await
        .assert_ok()
        .assert_json_path("actor", "7");
}

#[laravel::test(app = app)]
async fn a_route_recorded_as_anonymous_has_no_actor_and_keeps_the_request_id(app: Application) {
    app.get("/api/open")
        .header("authorization", "Bearer 7")
        .header("x-request-id", "req-1")
        .await
        .assert_ok()
        .assert_json_path("actor", Value::Null)
        .assert_json_path("correlation", "req-1");
}

#[laravel::test(app = app)]
async fn a_route_without_the_middleware_is_anonymous(app: Application) {
    app.get("/api/unrecorded")
        .acting_as(&User(7))
        .await
        .assert_ok()
        .assert_json_path("actor", Value::Null);
}

/// Before the guard, the middleware cannot tell a user from a guest, so it records neither.
#[laravel::test(app = app)]
async fn the_middleware_before_the_guard_fails_the_request(app: Application) {
    app.get("/api/misordered")
        .header("authorization", "Bearer 7")
        .await
        .assert_status(500);
}

#[test]
fn code_outside_an_application_is_anonymous() {
    assert_eq!(lamport::actor(), None);
}

/// A user taken for a guest would share the idempotency keys of every guest.
#[laravel::test(app = app)]
async fn a_user_whose_id_cannot_name_an_actor_is_refused(app: Application) {
    for id in [String::new(), "x".repeat(256)] {
        app.get("/api/members")
            .acting_as(&Member(id))
            .await
            .assert_server_error();
    }
}

#[laravel::test(app = app)]
async fn the_request_id_is_kept_for_a_user_and_for_a_guest(app: Application) {
    for request in [app.get("/api/recorded").acting_as(&User(7)), app.get("/api/recorded")] {
        request
            .header("x-request-id", "req-1")
            .await
            .assert_ok()
            .assert_json_path("correlation", "req-1");
    }
}

#[laravel::test(app = app)]
async fn log_lines_carry_nothing_that_was_recorded(app: Application) {
    app.get("/api/recorded")
        .acting_as(&User(7))
        .await
        .assert_ok()
        .assert_json_path("actor", "7")
        .assert_json_path("logged", json!({}));
}
