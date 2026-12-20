//! How large an event, or a durable command, may be.

/// The most a store keeps in one event or one durable command.
///
/// A command's fields come from a client's request, so without these limits a client would decide
/// how much a context stores, and how many index rows one event writes. An application sets them
/// with `LAMPORT_MAX_PAYLOAD_BYTES` and `LAMPORT_MAX_TAGS`; a store built in code starts from the
/// same defaults.
///
/// # Examples
///
/// ```
/// use lamport::Limits;
///
/// let limits = Limits { max_tags: 8, ..Limits::default() };
///
/// assert_eq!(limits.max_payload_bytes, 65_536);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest payload of an event or a durable command, in bytes of its JSON; by default
    /// 65,536.
    pub max_payload_bytes: usize,
    /// The most tags one event carries; by default 32.
    pub max_tags: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_payload_bytes: 64 * 1024,
            max_tags: 32,
        }
    }
}
