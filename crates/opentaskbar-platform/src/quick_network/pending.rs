//! Waiting for a join: one time limit for the whole request, and a clean end
//! when a newer request takes over.

use std::time::{Duration, Instant};

use super::connect::WifiConnectOutcome;
use super::wlan::Attempt;

/// Association, key exchange and address setup of one try. Slow access points
/// need far longer than a scan does.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Every stage of one request together. Only the last look at the link state
/// may end after it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the system may take to confirm that it gave a join up.
const ABANDON_TIMEOUT: Duration = Duration::from_secs(1);

/// When a request has to end.
pub(super) struct Limits<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> Limits<'a> {
    pub(super) fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self::within(REQUEST_TIMEOUT, cancelled)
    }

    fn within(time: Duration, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            deadline: Instant::now() + time,
            cancelled,
        }
    }

    /// Why no further step may start, or `None` while one may.
    pub(super) fn refusal(&self) -> Option<Attempt> {
        if (self.cancelled)() {
            Some(Attempt::new(WifiConnectOutcome::Superseded))
        } else if Instant::now() >= self.deadline {
            Some(Attempt::new(WifiConnectOutcome::TimedOut))
        } else {
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Wait {
    Settled,
    TimedOut,
    Cancelled,
}

/// Polls `pending` until it clears, `timeout` or the request runs out, or the
/// request is replaced.
pub(super) fn poll_until(
    mut pending: impl FnMut() -> bool,
    timeout: Duration,
    poll: Duration,
    limits: &Limits<'_>,
) -> Wait {
    let deadline = limits.deadline.min(Instant::now() + timeout);
    while pending() {
        if (limits.cancelled)() {
            return Wait::Cancelled;
        }
        if Instant::now() >= deadline {
            return Wait::TimedOut;
        }
        std::thread::sleep(poll);
    }
    Wait::Settled
}

/// A join the system is working on.
pub(super) trait PendingJoin {
    /// The reported result, or `None` while there is none.
    fn result(&self) -> Option<Attempt>;
    /// Whether the adapter is connected to the wanted network right now.
    fn is_linked(&self) -> bool;
    /// Makes the system give the join up.
    fn abandon(&self);
}

/// Waits for the result of `join`.
pub(super) fn finish(join: &impl PendingJoin, poll: Duration, limits: &Limits<'_>) -> Attempt {
    let mut result = None;
    let wait = poll_until(
        || {
            result = join.result();
            result.is_none()
        },
        JOIN_TIMEOUT,
        poll,
        limits,
    );
    if wait == Wait::Cancelled {
        // Left alone, the join would still connect later or report its failure
        // while the newer request waits for its own result.
        join.abandon();
        poll_until(
            || join.result().is_none(),
            ABANDON_TIMEOUT,
            poll,
            &Limits::within(ABANDON_TIMEOUT, &|| false),
        );
        return Attempt::new(WifiConnectOutcome::Superseded);
    }
    let attempt = result.unwrap_or(Attempt::new(WifiConnectOutcome::TimedOut));
    // A late or vague result does not prove that the link is down.
    if matches!(
        attempt.outcome,
        WifiConnectOutcome::TimedOut | WifiConnectOutcome::Failed
    ) && join.is_linked()
    {
        return Attempt {
            outcome: WifiConnectOutcome::Connected,
            ..attempt
        };
    }
    attempt
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::WifiConnectOutcome::{Connected, Failed, Superseded, TimedOut, WrongPassword};
    use super::*;

    const NO_WAIT: Duration = Duration::ZERO;

    #[derive(Default)]
    struct FakeJoin {
        result: Option<WifiConnectOutcome>,
        /// What the system reports once the join was given up.
        late_result: Option<WifiConnectOutcome>,
        linked: bool,
        abandoned: Cell<u32>,
        late_result_read: Cell<bool>,
    }

    impl PendingJoin for FakeJoin {
        fn result(&self) -> Option<Attempt> {
            let result = if self.abandoned.get() == 0 {
                self.result
            } else {
                self.late_result_read.set(self.late_result.is_some());
                self.late_result
            };
            result.map(Attempt::new)
        }

        fn is_linked(&self) -> bool {
            self.linked
        }

        fn abandon(&self) {
            self.abandoned.set(self.abandoned.get() + 1);
        }
    }

    #[test]
    fn no_step_starts_after_the_deadline_or_for_an_old_request() {
        let outcome = |limits: &Limits<'_>| limits.refusal().map(|attempt| attempt.outcome);
        assert_eq!(outcome(&Limits::new(&|| false)), None);
        assert_eq!(outcome(&Limits::within(NO_WAIT, &|| false)), Some(TimedOut));
        // The newer request is the reason that counts.
        assert_eq!(
            outcome(&Limits::within(NO_WAIT, &|| true)),
            Some(Superseded)
        );
    }

    #[test]
    fn stages_share_one_deadline() {
        let limits = Limits::within(Duration::from_millis(40), &|| false);
        let started = Instant::now();
        for _ in 0..5 {
            assert_eq!(
                poll_until(|| true, JOIN_TIMEOUT, Duration::from_millis(1), &limits),
                Wait::TimedOut
            );
        }
        assert!(started.elapsed() < JOIN_TIMEOUT);
        assert_eq!(limits.refusal().map(|end| end.outcome), Some(TimedOut));
    }

    #[test]
    fn polling_tells_done_late_and_replaced_apart() {
        let open = Limits::new(&|| false);
        let replaced = Limits::new(&|| true);
        let mut left = 3;
        let counting = || {
            left -= 1;
            left > 0
        };
        assert_eq!(
            poll_until(counting, JOIN_TIMEOUT, NO_WAIT, &open),
            Wait::Settled
        );
        assert_eq!(poll_until(|| true, NO_WAIT, NO_WAIT, &open), Wait::TimedOut);
        assert_eq!(
            poll_until(|| true, JOIN_TIMEOUT, NO_WAIT, &replaced),
            Wait::Cancelled
        );
    }

    #[test]
    fn replaced_join_is_given_up_and_its_late_result_consumed() {
        let join = FakeJoin {
            late_result: Some(Failed),
            // The old network may still look connected for a moment.
            linked: true,
            ..FakeJoin::default()
        };
        let attempt = finish(&join, NO_WAIT, &Limits::new(&|| true));
        assert_eq!(attempt.outcome, Superseded);
        assert_eq!(join.abandoned.get(), 1);
        assert!(join.late_result_read.get());
    }

    #[test]
    fn replaced_join_without_an_answer_delays_the_next_request_only_briefly() {
        let join = FakeJoin::default();
        let started = Instant::now();
        let attempt = finish(&join, Duration::from_millis(5), &Limits::new(&|| true));
        assert_eq!(attempt.outcome, Superseded);
        assert_eq!(join.abandoned.get(), 1);
        assert!(started.elapsed() < JOIN_TIMEOUT);
    }

    #[test]
    fn finished_join_counts_even_when_a_newer_request_waits() {
        let join = FakeJoin {
            result: Some(Connected),
            ..FakeJoin::default()
        };
        let attempt = finish(&join, NO_WAIT, &Limits::new(&|| true));
        assert_eq!(attempt.outcome, Connected);
        assert_eq!(join.abandoned.get(), 0);
    }

    #[test]
    fn link_state_decides_after_a_late_or_vague_result() {
        let late = Limits::within(NO_WAIT, &|| false);
        for (result, linked, outcome) in [
            (None, false, TimedOut),
            (None, true, Connected),
            (Some(Failed), false, Failed),
            (Some(Failed), true, Connected),
            (Some(WrongPassword), true, WrongPassword),
        ] {
            let join = FakeJoin {
                result,
                linked,
                ..FakeJoin::default()
            };
            assert_eq!(finish(&join, NO_WAIT, &late).outcome, outcome);
            // Disconnecting after a mere timeout would also stop the system
            // from returning to the previous network.
            assert_eq!(join.abandoned.get(), 0);
        }
    }
}
