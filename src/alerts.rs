use std::collections::HashMap;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Alert state machine
// ---------------------------------------------------------------------------

/// What the caller should do after reporting a condition this cycle.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// First failing cycle, but not yet enough consecutive failures to notify.
    Pending,
    /// The condition just crossed its debounce threshold: notify.
    Raised,
    /// Still failing and the reminder interval has passed: notify again.
    Reminder,
    /// A condition that had been notified is now healthy: notify recovery.
    Recovered,
}

struct State {
    streak: u32,
    notified_at: Option<Instant>,
}

/// Tracks ongoing fault conditions by key so that each one produces a
/// notification when it starts, a reminder every `remind_every` while it
/// lasts, and a recovery notice when it clears, instead of one notification
/// per control cycle.
pub struct Alerts {
    remind_every: Duration,
    active: HashMap<String, State>,
}

impl Alerts {
    pub fn new(remind_every: Duration) -> Self {
        Alerts { remind_every, active: HashMap::new() }
    }

    /// Report that `key` is failing this cycle.  A notification is due once
    /// the condition has failed `min_streak` cycles in a row.
    pub fn fail(&mut self, key: &str, now: Instant, min_streak: u32) -> Option<Event> {
        let st = self
            .active
            .entry(key.to_string())
            .or_insert(State { streak: 0, notified_at: None });
        st.streak = st.streak.saturating_add(1);

        match st.notified_at {
            None if st.streak >= min_streak.max(1) => {
                st.notified_at = Some(now);
                Some(Event::Raised)
            }
            None if st.streak == 1 => Some(Event::Pending),
            Some(t) if now.duration_since(t) >= self.remind_every => {
                st.notified_at = Some(now);
                Some(Event::Reminder)
            }
            _ => None,
        }
    }

    /// Whether `key` is failing and has been notified.
    pub fn is_notified(&self, key: &str) -> bool {
        self.active.get(key).is_some_and(|st| st.notified_at.is_some())
    }

    /// Report that `key` is healthy this cycle.
    pub fn ok(&mut self, key: &str) -> Option<Event> {
        match self.active.remove(key) {
            Some(State { notified_at: Some(_), .. }) => Some(Event::Recovered),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMIND: Duration = Duration::from_secs(600);

    #[test]
    fn raises_immediately_with_streak_one() {
        let mut a = Alerts::new(REMIND);
        let t = Instant::now();
        assert_eq!(a.fail("k", t, 1), Some(Event::Raised));
        assert_eq!(a.fail("k", t + Duration::from_secs(2), 1), None);
    }

    #[test]
    fn debounces_until_streak_reached() {
        let mut a = Alerts::new(REMIND);
        let t = Instant::now();
        assert_eq!(a.fail("k", t, 3), Some(Event::Pending));
        assert_eq!(a.fail("k", t, 3), None);
        assert!(!a.is_notified("k"));
        assert_eq!(a.fail("k", t, 3), Some(Event::Raised));
        assert!(a.is_notified("k"));
    }

    #[test]
    fn transient_failure_is_silent() {
        let mut a = Alerts::new(REMIND);
        let t = Instant::now();
        assert_eq!(a.fail("k", t, 2), Some(Event::Pending));
        assert_eq!(a.ok("k"), None);
        // Streak restarts after a healthy cycle.
        assert_eq!(a.fail("k", t, 2), Some(Event::Pending));
    }

    #[test]
    fn reminds_after_interval_then_recovers() {
        let mut a = Alerts::new(REMIND);
        let t = Instant::now();
        assert_eq!(a.fail("k", t, 1), Some(Event::Raised));
        assert_eq!(a.fail("k", t + Duration::from_secs(599), 1), None);
        assert_eq!(a.fail("k", t + REMIND, 1), Some(Event::Reminder));
        assert_eq!(a.fail("k", t + REMIND + Duration::from_secs(2), 1), None);
        assert_eq!(a.ok("k"), Some(Event::Recovered));
        assert_eq!(a.ok("k"), None);
    }

    #[test]
    fn keys_are_independent() {
        let mut a = Alerts::new(REMIND);
        let t = Instant::now();
        assert_eq!(a.fail("a", t, 1), Some(Event::Raised));
        assert_eq!(a.fail("b", t, 1), Some(Event::Raised));
        assert_eq!(a.ok("a"), Some(Event::Recovered));
        assert_eq!(a.fail("b", t, 1), None);
    }
}
