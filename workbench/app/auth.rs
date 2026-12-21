//! Who uses the workbench: students, each with a bearer token.

use std::future::ready;

use laravel::auth::{Authenticatable, RequestGuard};
use laravel::hash::PasswordHash;
use laravel::prelude::*;

/// What every token starts with, before the student's name.
const PREFIX: &str = "token-";

/// The longest name a student may have, in bytes.
const MAX_NAME_BYTES: usize = 100;

/// A student, known by name, with the email their account would have.
#[derive(Debug, Clone)]
pub struct Student {
    pub name: String,
    pub email: String,
}

impl Authenticatable for Student {
    type Id = String;

    fn auth_id(&self) -> String {
        self.name.clone()
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// Finds the student whose token a request carries.
///
/// This proves nothing, since anyone can write a student's token: it stands in for an application's
/// own guard, which looks the token up. A rule needs no table, which the memory store's workbench
/// hasn't got, and gives a race as many students as it asks for.
pub struct Tokens;

impl RequestGuard for Tokens {
    type User = Student;

    fn user(&self, request: &mut Request) -> impl Future<Output = laravel::Result<Option<Student>>> {
        let name = request.bearer_token().and_then(|token| token.strip_prefix(PREFIX));
        let student = name
            .filter(|name| !name.is_empty() && name.len() <= MAX_NAME_BYTES)
            .map(|name| Student {
                name: name.to_owned(),
                email: format!("{name}@example.com"),
            });
        ready(Ok(student))
    }
}

/// Returns the bearer token of the student named `name`.
pub fn token(name: &str) -> String {
    format!("{PREFIX}{name}")
}
