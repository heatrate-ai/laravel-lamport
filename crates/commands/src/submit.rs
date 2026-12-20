//! Why submitting a durable command failed, with the HTTP status a handler answers.

use std::error::Error as StdError;
use std::fmt;

use lamport_core::Error;
use laravel::http::StatusCode;

/// Why a durable command was not submitted: invalid input, or a failure.
///
/// `?` in a handler turns it into a [`laravel::Error`] with an HTTP status: `422` for invalid
/// input, with what broke the rule as the message, and for a failure, the store's [`Error`] as
/// it is, a `500` unless the application maps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    /// The idempotency key broke the rule for names or was submitted before for another command,
    /// or the command's payload or its logged context values are over the store's
    /// [limit](lamport_core::Limits), as input from a client may.
    Invalid(Error),
    /// The store failed, the command did not serialize or is not registered, or the submission
    /// was set up wrongly: an undeclared context, or no application context.
    Failed(Error),
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) | Self::Failed(error) => error.fmt(f),
        }
    }
}

/// Turns a submission's error into a Laravel error with an HTTP status, so handlers use `?`.
impl From<SubmitError> for laravel::Error {
    fn from(error: SubmitError) -> Self {
        match error {
            SubmitError::Failed(error) => Self::from(error),
            invalid @ SubmitError::Invalid(_) => Self::new(StatusCode::UNPROCESSABLE_ENTITY, Invalid(invalid)),
        }
    }
}

/// Invalid input as a standard error, which [`laravel::Error`] carries.
#[derive(Debug)]
struct Invalid(SubmitError);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl StdError for Invalid {}
