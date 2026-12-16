// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Bounded retry policy for an accessibility walk when an application is
//! momentarily unresponsive.
//!
//! A browser or heavy desktop app can block its main thread for a couple of
//! seconds during layout, navigation, or scripting, causing the first
//! accessibility call in a walk to wait out the messaging timeout and report
//! `app_unresponsive`. Retrying once after a short grace pause recovers from
//! transient stalls without forcing an extra caller turn, while still failing
//! promptly with `app_unresponsive` when the application is genuinely frozen.

use std::time::Duration;

/// Bounded retry settings for a transient `app_unresponsive` walk attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnresponsiveWalkRetry {
    /// Maximum number of retries after the first timed-out attempt.
    pub max_retries: u32,
    /// Grace pause before each retry, matching
    /// [`crate::background_retry::RetryPolicy::DEFAULT`].
    pub pause: Duration,
}

impl UnresponsiveWalkRetry {
    /// One retry after 250 ms: keeps worst-case frozen-app latency bounded
    /// inside `get_window_state`'s backstop while letting transient main-thread
    /// stalls recover automatically.
    pub const DEFAULT: Self = Self {
        max_retries: 1,
        pause: Duration::from_millis(250),
    };
}

impl Default for UnresponsiveWalkRetry {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Stateful counter that hands out at most `policy.max_retries` grace pauses
/// for a single walk, refusing a retry when another attempt of the same length
/// would overrun the caller's outer backstop budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnresponsiveRetryBudget {
    policy: UnresponsiveWalkRetry,
    retries: u32,
}

impl UnresponsiveRetryBudget {
    pub const fn new(policy: UnresponsiveWalkRetry) -> Self {
        Self { policy, retries: 0 }
    }

    pub const fn default_budget() -> Self {
        Self::new(UnresponsiveWalkRetry::DEFAULT)
    }

    /// Consume one retry if the budget allows and another attempt of length
    /// `last_attempt` plus the grace pause fits within `max_total_wait`,
    /// returning the pause to wait before retrying.
    pub fn next_pause_within(
        &mut self,
        elapsed_so_far: Duration,
        last_attempt: Duration,
        max_total_wait: Duration,
    ) -> Option<Duration> {
        if self.retries >= self.policy.max_retries {
            return None;
        }
        let projected = elapsed_so_far
            .saturating_add(self.policy.pause)
            .saturating_add(last_attempt);
        if projected > max_total_wait {
            return None;
        }
        self.retries += 1;
        Some(self.policy.pause)
    }

    /// Number of retries already consumed.
    pub const fn retries_used(&self) -> u32 {
        self.retries
    }
}

impl Default for UnresponsiveRetryBudget {
    fn default() -> Self {
        Self::default_budget()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_allows_one_bounded_retry_then_stops() {
        let mut budget = UnresponsiveRetryBudget::default();
        let attempt = Duration::from_secs(2);
        let max_total = Duration::from_secs(6);
        assert_eq!(budget.retries_used(), 0);
        assert_eq!(
            budget.next_pause_within(attempt, attempt, max_total),
            Some(UnresponsiveWalkRetry::DEFAULT.pause)
        );
        assert_eq!(budget.retries_used(), 1);
        assert_eq!(budget.next_pause_within(attempt, attempt, max_total), None);
        assert_eq!(budget.retries_used(), 1);
    }

    #[test]
    fn refuses_retry_when_second_attempt_would_overrun_backstop_budget() {
        let mut budget = UnresponsiveRetryBudget::default();
        // A 4 s first attempt (e.g. enablement timeout + copy_top_level timeout)
        // would project to 8.25 s on retry, exceeding a 6 s safe ceiling.
        let attempt = Duration::from_secs(4);
        assert_eq!(
            budget.next_pause_within(attempt, attempt, Duration::from_secs(6)),
            None
        );
        assert_eq!(budget.retries_used(), 0);
    }

    #[test]
    fn zero_max_retries_never_hands_out_a_pause() {
        let mut budget = UnresponsiveRetryBudget::new(UnresponsiveWalkRetry {
            max_retries: 0,
            pause: Duration::from_millis(250),
        });
        assert_eq!(
            budget.next_pause_within(
                Duration::from_secs(2),
                Duration::from_secs(2),
                Duration::from_secs(10),
            ),
            None
        );
        assert_eq!(budget.retries_used(), 0);
    }

    #[test]
    fn default_pause_matches_background_retry_unresponsive_pause() {
        assert_eq!(
            UnresponsiveWalkRetry::DEFAULT.pause,
            crate::background_retry::RetryPolicy::DEFAULT.unresponsive_pause
        );
    }
}
