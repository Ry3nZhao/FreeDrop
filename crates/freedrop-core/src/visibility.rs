//! Visibility state machine.
//!
//! `everyone` is deliberately temporary: after [`EVERYONE_DURATION`] it falls
//! back to `mine`, like AirDrop's "Everyone for 10 Minutes".

use std::time::Duration;

use crate::model::{Visibility, VisibilityState};

/// How long `everyone` lasts before reverting to `mine`.
pub const EVERYONE_DURATION: Duration = Duration::from_secs(10 * 60);

/// Holds the selected visibility and applies the expiry rule.
///
/// All methods take the current time explicitly (milliseconds since the Unix
/// epoch) so the logic is deterministic and testable.
#[derive(Clone, Debug)]
pub struct VisibilityController {
    state: VisibilityState,
}

impl VisibilityController {
    /// Restore from persisted state, normalising anything stale.
    pub fn restore(persisted: VisibilityState, now_ms: u64) -> Self {
        let mut controller = VisibilityController { state: persisted };
        if controller.state.mode == Visibility::Everyone
            && controller.state.everyone_until.is_none()
        {
            // Should not happen; be conservative.
            controller.state.mode = Visibility::Mine;
        }
        if controller.state.mode != Visibility::Everyone {
            controller.state.everyone_until = None;
        }
        controller.expire(now_ms);
        controller
    }

    /// Select a mode. Choosing `everyone` (again) restarts the countdown.
    pub fn set(&mut self, mode: Visibility, now_ms: u64) -> VisibilityState {
        self.state = VisibilityState {
            mode,
            everyone_until: (mode == Visibility::Everyone)
                .then(|| now_ms + EVERYONE_DURATION.as_millis() as u64),
        };
        self.state
    }

    /// Apply the expiry rule. Returns true if the mode changed.
    pub fn expire(&mut self, now_ms: u64) -> bool {
        match self.state {
            VisibilityState {
                mode: Visibility::Everyone,
                everyone_until: Some(until),
            } if now_ms >= until => {
                self.state = VisibilityState {
                    mode: Visibility::Mine,
                    everyone_until: None,
                };
                true
            }
            _ => false,
        }
    }

    /// The state as of `now_ms`. Does not modify the controller, so callers
    /// that must report the change still see it through [`Self::expire`].
    pub fn current(&self, now_ms: u64) -> VisibilityState {
        let mut copy = self.clone();
        copy.expire(now_ms);
        copy.state
    }

    /// The pending expiry moment, if any.
    pub fn deadline(&self) -> Option<u64> {
        self.state.everyone_until
    }
}

impl Default for VisibilityController {
    /// New installations start in `mine`, the private default.
    fn default() -> Self {
        VisibilityController {
            state: VisibilityState {
                mode: Visibility::Mine,
                everyone_until: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;
    const TEN_MIN: u64 = 10 * 60 * 1000;

    #[test]
    fn default_is_mine() {
        let c = VisibilityController::default();
        assert_eq!(c.current(T0).mode, Visibility::Mine);
        assert_eq!(c.deadline(), None);
    }

    #[test]
    fn everyone_expires_to_mine_after_ten_minutes() {
        let mut c = VisibilityController::default();
        let state = c.set(Visibility::Everyone, T0);
        assert_eq!(state.mode, Visibility::Everyone);
        assert_eq!(state.everyone_until, Some(T0 + TEN_MIN));

        assert_eq!(c.current(T0 + TEN_MIN - 1).mode, Visibility::Everyone);
        assert!(!c.expire(T0 + TEN_MIN - 1));

        assert!(c.expire(T0 + TEN_MIN));
        let state = c.current(T0 + TEN_MIN);
        assert_eq!(state.mode, Visibility::Mine);
        assert_eq!(state.everyone_until, None);
        // Expiry is reported once.
        assert!(!c.expire(T0 + TEN_MIN + 1));
    }

    #[test]
    fn choosing_everyone_again_restarts_the_countdown() {
        let mut c = VisibilityController::default();
        c.set(Visibility::Everyone, T0);
        c.set(Visibility::Everyone, T0 + 60_000);
        assert_eq!(c.deadline(), Some(T0 + 60_000 + TEN_MIN));
        assert_eq!(c.current(T0 + TEN_MIN + 1).mode, Visibility::Everyone);
    }

    #[test]
    fn off_and_mine_never_expire() {
        let mut c = VisibilityController::default();
        c.set(Visibility::Off, T0);
        assert_eq!(c.current(T0 + 100 * TEN_MIN).mode, Visibility::Off);
        c.set(Visibility::Mine, T0);
        assert_eq!(c.current(T0 + 100 * TEN_MIN).mode, Visibility::Mine);
    }

    #[test]
    fn leaving_everyone_clears_the_deadline() {
        let mut c = VisibilityController::default();
        c.set(Visibility::Everyone, T0);
        c.set(Visibility::Off, T0 + 1);
        assert_eq!(c.deadline(), None);
        assert_eq!(c.current(T0 + 2 * TEN_MIN).mode, Visibility::Off);
    }

    #[test]
    fn restore_applies_expiry_that_happened_while_stopped() {
        let persisted = VisibilityState {
            mode: Visibility::Everyone,
            everyone_until: Some(T0 + TEN_MIN),
        };
        let still = VisibilityController::restore(persisted, T0 + 1000);
        assert_eq!(still.current(T0 + 1000).mode, Visibility::Everyone);

        let expired = VisibilityController::restore(persisted, T0 + TEN_MIN + 1);
        assert_eq!(expired.current(T0 + TEN_MIN + 1).mode, Visibility::Mine);

        let broken = VisibilityState {
            mode: Visibility::Everyone,
            everyone_until: None,
        };
        let fixed = VisibilityController::restore(broken, T0);
        assert_eq!(fixed.current(T0).mode, Visibility::Mine);
    }
}
