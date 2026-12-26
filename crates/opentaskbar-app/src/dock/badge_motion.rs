//! Short badge transitions of the dock icons (`MicroAnimations`).
//!
//! A badge pops in, bumps when its count rises and shrinks away when it clears. Poses come
//! from the frame time, so only the transform and opacity of the existing badge visual
//! change and a finished badge reports inactive, which lets the frame producer park.

use crate::design::tokens::cubic_ease_out;
use crate::dock::UNREAD_DOT_BADGE;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const APPEAR: Duration = Duration::from_millis(220);
const BUMP: Duration = Duration::from_millis(180);
const CLEAR: Duration = Duration::from_millis(140);
/// Back-ease overshoot of an appearing badge (about 6 % past its size).
const OVERSHOOT: f32 = 1.2;

/// Scale about the badge center and opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BadgePose {
    pub(crate) scale: f32,
    pub(crate) opacity: f32,
}

impl BadgePose {
    pub(crate) const REST: Self = Self {
        scale: 1.0,
        opacity: 1.0,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BadgeMove {
    Appear,
    Bump,
    Clear,
}

impl BadgeMove {
    const fn duration(self) -> Duration {
        match self {
            Self::Appear => APPEAR,
            Self::Bump => BUMP,
            Self::Clear => CLEAR,
        }
    }

    /// Pose at normalized time `t` (`0..=1`).
    fn pose(self, t: f32) -> BadgePose {
        match self {
            Self::Appear => {
                let back = t - 1.0;
                BadgePose {
                    scale: 1.0 + (OVERSHOOT + 1.0) * back * back * back + OVERSHOOT * back * back,
                    opacity: cubic_ease_out(t * 2.0),
                }
            }
            Self::Bump => BadgePose {
                scale: 1.0 + 0.18 * (t * std::f32::consts::PI).sin(),
                opacity: 1.0,
            },
            Self::Clear => {
                let gone = cubic_ease_out(t);
                BadgePose {
                    scale: 1.0 - 0.5 * gone,
                    opacity: 1.0 - gone,
                }
            }
        }
    }
}

#[derive(Debug)]
struct Badge {
    count: u32,
    /// Count painted while the badge clears.
    painted: u32,
    motion: Option<(BadgeMove, Instant)>,
}

/// Badge motion per slot key. Empty while the option is off.
#[derive(Debug, Default)]
pub(crate) struct BadgeMotion {
    badges: HashMap<String, Badge>,
}

/// Order of a badge for the bump: an unread dot ranks like a single item.
const fn rank(count: u32) -> u32 {
    if count == UNREAD_DOT_BADGE { 1 } else { count }
}

impl BadgeMotion {
    /// Records the count of one slot and returns what to paint now. A slot seen for the
    /// first time is settled, so a starting dock shows its badges at once. `allowed` is
    /// asked only when the count changed; without it the badge jumps to its new state.
    pub(crate) fn observe(
        &mut self,
        key: &str,
        count: u32,
        now: Instant,
        allowed: impl FnOnce() -> bool,
    ) -> (u32, BadgePose) {
        let Some(badge) = self.badges.get_mut(key) else {
            self.badges.insert(
                key.to_owned(),
                Badge {
                    count,
                    painted: count,
                    motion: None,
                },
            );
            return (count, BadgePose::REST);
        };
        if badge.count != count {
            let next = if count == 0 {
                Some(BadgeMove::Clear)
            } else if badge.count == 0 {
                Some(BadgeMove::Appear)
            } else if rank(count) > rank(badge.count) {
                Some(BadgeMove::Bump)
            } else {
                None
            };
            // A badge that is still appearing only takes over the new number.
            let appearing = count != 0 && matches!(badge.motion, Some((BadgeMove::Appear, _)));
            if !appearing {
                badge.motion = next.filter(|_| allowed()).map(|kind| (kind, now));
            }
            badge.count = count;
            if count != 0 {
                badge.painted = count;
            }
        }
        match badge.motion {
            Some((kind, started)) => {
                let elapsed = now.saturating_duration_since(started);
                let t = elapsed.as_secs_f32() / kind.duration().as_secs_f32();
                if t < 1.0 {
                    (badge.painted, kind.pose(t))
                } else {
                    (count, BadgePose::REST)
                }
            }
            None => (count, BadgePose::REST),
        }
    }

    /// Ends the transitions that ran out. `true` while one ran since the last frame, so the
    /// final frame still paints the resting state.
    pub(crate) fn step(&mut self, now: Instant) -> bool {
        let mut moving = false;
        for badge in self.badges.values_mut() {
            if let Some((kind, started)) = badge.motion {
                moving = true;
                if now.saturating_duration_since(started) >= kind.duration() {
                    badge.motion = None;
                }
            }
        }
        moving
    }

    pub(crate) fn active(&self) -> bool {
        self.badges.values().any(|badge| badge.motion.is_some())
    }

    /// Motion off: every badge is at rest.
    pub(crate) fn snap(&mut self) {
        for badge in self.badges.values_mut() {
            badge.motion = None;
        }
    }

    /// Forgets every badge, for example when the option is turned off.
    pub(crate) fn clear(&mut self) {
        self.badges.clear();
    }

    /// Drops closed slots once there are more entries than slots.
    pub(crate) fn prune<'a>(&mut self, keys: impl ExactSizeIterator<Item = &'a str> + Clone) {
        if self.badges.len() > keys.len() {
            self.badges
                .retain(|key, _| keys.clone().any(|live| live == key));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn seen(count: u32, now: Instant) -> BadgeMotion {
        let mut motion = BadgeMotion::default();
        assert_eq!(
            motion.observe("app", count, now, || panic!("nothing changed")),
            (count, BadgePose::REST)
        );
        motion
    }

    #[test]
    fn a_first_seen_badge_is_settled_and_a_steady_one_never_asks_for_frames() {
        let start = Instant::now();
        let mut motion = seen(3, start);
        assert!(!motion.active() && !motion.step(start));
        for step in 0..100 {
            let now = start + ms(step * 16);
            motion.observe("app", 3, now, || panic!("nothing changed"));
            assert!(!motion.step(now));
        }
    }

    #[test]
    fn a_new_badge_pops_in_and_then_goes_idle() {
        let start = Instant::now();
        let mut motion = seen(0, start);
        let (count, pose) = motion.observe("app", 2, start, || true);
        assert_eq!(count, 2);
        assert!(pose.scale.abs() < 1e-5 && pose.opacity == 0.0);
        assert!(motion.active());
        let mut largest = 0.0_f32;
        for step in 1..22 {
            let (_, pose) = motion.observe("app", 2, start + ms(step * 10), || true);
            assert!((0.0..=1.0).contains(&pose.opacity));
            largest = largest.max(pose.scale);
        }
        assert!(largest > 1.0 && largest < 1.1, "{largest}");
        let end = start + APPEAR;
        assert!(motion.step(end), "the last frame paints the resting badge");
        assert_eq!(motion.observe("app", 2, end, || true), (2, BadgePose::REST));
        assert!(!motion.active() && !motion.step(end));
    }

    #[test]
    fn a_cleared_badge_keeps_its_number_until_it_is_gone() {
        let start = Instant::now();
        let mut motion = seen(7, start);
        let (count, pose) = motion.observe("app", 0, start + ms(0), || true);
        assert_eq!((count, pose), (7, BadgePose::REST));
        let (count, pose) = motion.observe("app", 0, start + ms(70), || true);
        assert_eq!(count, 7);
        assert!(pose.opacity < 1.0 && pose.scale < 1.0);
        assert_eq!(motion.observe("app", 0, start + CLEAR, || true).0, 0);
        assert!(motion.step(start + CLEAR));
        assert!(!motion.active());
    }

    #[test]
    fn only_a_rising_count_bumps() {
        let start = Instant::now();
        for (from, to, bumps) in [
            (1, 2, true),
            (5, 4, false),
            (UNREAD_DOT_BADGE, 3, true),
            (3, UNREAD_DOT_BADGE, false),
        ] {
            let mut motion = seen(from, start);
            assert_eq!(motion.observe("app", to, start, || true).0, to);
            assert_eq!(motion.active(), bumps, "{from} -> {to}");
        }
    }

    #[test]
    fn reduced_motion_jumps_and_a_running_transition_can_be_dropped() {
        let start = Instant::now();
        let mut motion = seen(4, start);
        assert_eq!(
            motion.observe("app", 0, start, || false),
            (0, BadgePose::REST)
        );
        assert!(!motion.active());
        motion.observe("app", 9, start, || true);
        motion.snap();
        assert_eq!(
            motion.observe("app", 9, start + ms(10), || true),
            (9, BadgePose::REST)
        );
        assert!(!motion.active());
    }

    #[test]
    fn closed_slots_are_forgotten() {
        let start = Instant::now();
        let mut motion = seen(1, start);
        motion.observe("other", 1, start, || true);
        motion.prune(["app", "other"].into_iter());
        assert_eq!(motion.badges.len(), 2);
        motion.prune(["other"].into_iter());
        assert_eq!(motion.badges.len(), 1);
        motion.clear();
        assert!(motion.badges.is_empty());
    }
}
