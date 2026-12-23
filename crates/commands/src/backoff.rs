//! How long a command waits before it runs again, after its condition failed.
//!
//! Commands that run again at once read the same events and lose to the same append. Each wait is
//! a random time under a ceiling, so that the commands spread out, and the ceiling doubles with
//! each wait, so that the more often a command loses, the more room it leaves the others.

use std::time::Duration;

/// What the first wait stays under.
///
/// Measured with 200 requests at once on a pool of ten connections: where each of them must
/// append, a first ceiling of 5 ms leaves one conflict in twenty of those met without a wait, and
/// where ten of them may, it makes the slowest answer no slower.
const FIRST_CEILING: Duration = Duration::from_millis(5);

/// What the waits of one execution stay under, all together, however often it runs again.
///
/// A worker holds its claim on a durable command through the waits, so the cap is far below any
/// lease.
const CAP: Duration = Duration::from_secs(1);

/// The waits of one execution, between its runs.
#[derive(Debug, Default)]
pub(crate) struct Waits {
    reruns: u32,
    waited: Duration,
}

impl Waits {
    /// Returns what the next wait stays under: the first ceiling, doubled with each wait so far,
    /// and never more than the cap has left.
    fn ceiling(&self) -> Duration {
        let doubled = 2_u32
            .checked_pow(self.reruns)
            .and_then(|times| FIRST_CEILING.checked_mul(times))
            .unwrap_or(CAP);
        doubled.min(CAP.saturating_sub(self.waited))
    }

    /// Returns the next wait: a random time under its ceiling.
    pub(crate) fn next(&mut self) -> Duration {
        self.next_by(|bound| fastrand::u64(..bound))
    }

    /// Returns the next wait, which `pick` chooses in nanoseconds, under the bound it is given.
    fn next_by(&mut self, pick: impl FnOnce(u64) -> u64) -> Duration {
        let ceiling = u64::try_from(self.ceiling().as_nanos()).unwrap_or(u64::MAX);
        let wait = Duration::from_nanos(if ceiling == 0 { 0 } else { pick(ceiling) });
        self.reruns = self.reruns.saturating_add(1);
        self.waited = self.waited.saturating_add(wait);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Picks the longest wait there is under the bound.
    fn longest(bound: u64) -> u64 {
        bound - 1
    }

    #[test]
    fn each_wait_is_under_its_ceiling_and_the_ceilings_double() {
        let mut waits = Waits::default();
        let mut ceilings = Vec::new();

        for _ in 0..5 {
            let ceiling = waits.ceiling();
            let wait = waits.next_by(longest);
            assert!(wait < ceiling, "{wait:?} is not under {ceiling:?}");
            ceilings.push(ceiling);
        }

        assert_eq!(ceilings, [1, 2, 4, 8, 16].map(|times| FIRST_CEILING * times));
    }

    #[test]
    fn a_wait_can_be_nothing() {
        let mut waits = Waits::default();

        assert_eq!(waits.next_by(|_| 0), Duration::ZERO);
        assert_eq!(
            waits.ceiling(),
            FIRST_CEILING * 2,
            "the ceiling doubles whatever the wait was"
        );
    }

    #[test]
    fn the_waits_of_an_execution_stay_under_the_cap_however_often_it_runs_again() {
        let mut waits = Waits::default();

        let waited: Duration = (0..10_000).map(|_| waits.next_by(longest)).sum();

        assert!(waited < CAP, "{waited:?}");
        assert!(waited > CAP / 2, "the longest waits use most of the cap: {waited:?}");
    }
}
