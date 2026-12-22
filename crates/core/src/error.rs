//! The error type every Lamport crate returns, and the macros that build it.

/// An error from the event store, a command, or a processor.
///
/// `Internal` means a bug in Lamport: an invariant did not hold. `Unsupported` means a valid
/// request that Lamport does not handle.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An append's condition failed: an event its criteria select was appended at or after its
    /// marker. Reading again and deciding again may succeed.
    #[error("the append's condition failed: a matching event was appended since it was read")]
    ConditionFailed,

    /// Input that breaks a rule, such as an empty tag key or a payload that is not JSON.
    #[error("invalid input: {0}")]
    Invalid(String),

    /// An internal invariant did not hold. This is always a bug in Lamport.
    #[error("internal invariant violated: {0}")]
    Internal(String),

    /// The database failed or could not be reached. The message names the database's error code
    /// and the query, never the database's own message, which can quote a payload. When a
    /// context's tables are missing or lack a column, it also names the context and says what
    /// creates or upgrades them.
    #[error("the database failed: {0}")]
    Storage(String),

    /// A valid request that Lamport does not handle.
    #[error("operation unsupported: {0}")]
    Unsupported(String),
}

/// A `Result` whose error is a Lamport [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Renders the macro call's source location in debug builds, and nothing in release builds.
#[doc(hidden)]
#[macro_export]
macro_rules! __location {
    () => {
        if cfg!(debug_assertions) {
            format!("in {}:{}:{}: ", file!(), line!(), column!())
        } else {
            String::new()
        }
    };
}

/// Builds an [`Error::Internal`] from `format!` arguments, prefixed with the location in debug builds.
#[doc(hidden)]
#[macro_export]
macro_rules! internal_err {
    ($($arg:tt)*) => {
        $crate::Error::Internal(format!("{}{}", $crate::__location!(), format_args!($($arg)*)))
    };
}

/// Returns an [`Error::Internal`] from the current function. Use it where `unreachable!` would go.
#[doc(hidden)]
#[macro_export]
macro_rules! internal {
    ($($arg:tt)*) => {
        return Err($crate::internal_err!($($arg)*).into())
    };
}

/// Returns an [`Error::Unsupported`] from the current function. Use it where `todo!` would go.
#[doc(hidden)]
#[macro_export]
macro_rules! unsupported {
    ($($arg:tt)*) => {
        return Err($crate::Error::Unsupported(format!("{}{}", $crate::__location!(), format_args!($($arg)*))).into())
    };
}

/// Returns an [`Error::Internal`] from the current function unless the condition holds.
///
/// Library code uses it instead of `assert!`, so a broken invariant fails one call instead of
/// taking the process down.
#[doc(hidden)]
#[macro_export]
macro_rules! invariant {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            $crate::internal!($($arg)+);
        }
    };
    ($cond:expr) => {
        if !$cond {
            $crate::internal!("invariant failed: {}", stringify!($cond));
        }
    };
}

/// Returns an [`Error::Internal`] from the current function unless both values are equal. The
/// message shows both values.
#[doc(hidden)]
#[macro_export]
macro_rules! invariant_eq {
    ($left:expr, $right:expr $(,)?) => {
        $crate::invariant_eq!($left, $right, "{} == {}", stringify!($left), stringify!($right))
    };
    ($left:expr, $right:expr, $($arg:tt)+) => {
        match (&$left, &$right) {
            (left, right) => {
                if left != right {
                    $crate::internal!("{} (left: {:?}, right: {:?})", format_args!($($arg)+), left, right);
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use crate::{Error, Result};

    fn checked(value: u32) -> Result<u32> {
        crate::invariant!(value < 10, "value {value} is out of range");
        Ok(value)
    }

    fn checked_without_message(value: u32) -> Result<u32> {
        crate::invariant!(value < 10);
        Ok(value)
    }

    fn equal(left: u32, right: u32) -> Result<()> {
        crate::invariant_eq!(left, right, "widths differ");
        Ok(())
    }

    fn message(result: Result<impl std::fmt::Debug>) -> String {
        match result {
            Err(Error::Internal(message)) => message,
            other => panic!("expected an internal error, got {other:?}"),
        }
    }

    #[test]
    fn an_invariant_that_holds_lets_the_function_continue() {
        assert_eq!(checked(3), Ok(3));
        assert_eq!(equal(4, 4), Ok(()));
    }

    #[test]
    fn a_broken_invariant_returns_an_internal_error_with_its_message() {
        assert!(message(checked(12)).ends_with("value 12 is out of range"));
    }

    #[test]
    fn a_broken_invariant_without_a_message_names_its_condition() {
        assert!(message(checked_without_message(12)).ends_with("invariant failed: value < 10"));
    }

    #[test]
    fn a_broken_equality_shows_both_values() {
        assert!(message(equal(3, 4)).ends_with("widths differ (left: 3, right: 4)"));
    }

    #[test]
    fn debug_builds_prefix_the_location() {
        assert!(message(checked(12)).starts_with("in crates/core/src/error.rs:"));
    }

    #[test]
    fn unsupported_returns_an_unsupported_error() {
        fn window() -> Result<()> {
            crate::unsupported!("window functions");
        }
        assert!(matches!(window(), Err(Error::Unsupported(message)) if message.ends_with("window functions")));
    }
}
