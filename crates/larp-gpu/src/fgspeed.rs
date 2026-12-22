//! Frame generation paused while the camera moves fast (a driven vehicle):
//! there the shadow and lower edge of what the camera follows stay put on
//! the screen over ground that streams past, the motion vectors carry the
//! ground's motion under them, and FSR's generated pictures draw them out
//! behind it. While the camera's pivot speed in the world is over
//! `LARP_FG_PAUSE_SPEED` units a second (the title's units, metres: 10 by
//! default, `0` or `off`: never) for [`ENTER_HOLD`] frames, the title's own
//! frames are shown as they are; generation comes back once the speed has
//! stayed under 70% of that for [`HOLD`] frames, so it does not flap at the
//! threshold.
//!
//! Third-person orbit displacement (`position = pivot + r * camera_back`, with
//! `r` clamped to [`ORBIT_MAX_RADIUS`]) is projected out before measuring
//! speed so whipping the camera around with a mouse — on foot or in a slow
//! vehicle — never trips the driving pause, and spinning while already driving
//! fast does not flicker generation back on mid-turn.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The default threshold, units (metres) a second: about 36 km/h, over a
/// run on foot, under a vehicle at speed.
const DEFAULT_THRESHOLD: f32 = 10.0;
/// Generation resumes under this share of the threshold.
const RESUME_SHARE: f32 = 0.7;
/// Consecutive fast frames required before pausing, so a single-frame wall
/// bounce or camera-distance pop cannot trigger a full pause window.
const ENTER_HOLD: u32 = 6;
/// Frames under the resume speed before generation resumes.
const HOLD: u32 = 30;
/// Maximum third-person orbit radius (metres) subtracted from per-frame
/// camera translation when the view rotates (slightly above `framewarp`'s
/// `6.0 m` cap to cover zoomed-out vehicle cameras).
const ORBIT_MAX_RADIUS: f32 = 7.0;
/// Minimum squared `camera_back` chord change before projecting out orbit
/// displacement (~0.0001 rad).
const MIN_TURN_CHORD_SQ: f32 = 1e-8;
/// Chord-change rate (roughly rad/s) treated as an active fast camera turn;
/// while already paused at driving speed, fast turns with large raw motion
/// hold the pause state instead of falsely decaying toward resume.
const SPIN_CHORD_PER_SEC: f32 = 1.0;
/// The smoothing's weight of each new sample.
const ALPHA: f32 = 0.25;
/// A move longer than this between two frames is a jump (a cut, a
/// teleport), not a speed.
const JUMP: f32 = 30.0;
/// Samples further apart than this start the measure again.
const GAP: Duration = Duration::from_millis(500);

/// The threshold `LARP_FG_PAUSE_SPEED` asks for; `None`: never paused.
pub(crate) fn threshold() -> Option<f32> {
    static THRESHOLD: OnceLock<Option<f32>> = OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        let asked = std::env::var("LARP_FG_PAUSE_SPEED").unwrap_or_default();
        let t = parse(&asked);
        match t {
            Some(t) => tracing::info!(
                threshold = t,
                resume = t * RESUME_SHARE,
                enter_hold = ENTER_HOLD,
                orbit_max_radius = ORBIT_MAX_RADIUS,
                "frame generation: paused while the camera pivot moves faster than this (units a second, \
                 orbit rotation subtracted, LARP_FG_PAUSE_SPEED; 0 turns it off)"
            ),
            None => tracing::info!("frame generation: never paused for the camera's speed (LARP_FG_PAUSE_SPEED=0)"),
        }
        t
    })
}

fn parse(asked: &str) -> Option<f32> {
    let asked = asked.trim().to_ascii_lowercase();
    match asked.as_str() {
        "" | "default" | "0" | "off" | "false" | "no" => None,
        "on" | "true" | "yes" => Some(DEFAULT_THRESHOLD),
        n => match n.parse::<f32>() {
            Ok(v) if v.is_finite() && v > 0.0 => Some(v),
            Ok(_) => None,
            Err(_) => {
                tracing::warn!(asked = n, "frame generation: LARP_FG_PAUSE_SPEED is no number; keeping speed pause off");
                None
            }
        },
    }
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

/// Removes third-person orbit translation (`r * delta_back`, `0 <= r <= ORBIT_MAX_RADIUS`)
/// from `d_pos` using the exact least-squares projection onto `d_back`.
/// For any `position = pivot + R * back` with `R <= ORBIT_MAX_RADIUS`, the
/// returned distance is guaranteed `<= ||delta_pivot||`.
fn pivot_displacement(d_pos: [f32; 3], d_back: [f32; 3], d_back_sq: f32) -> f32 {
    if d_back_sq < MIN_TURN_CHORD_SQ {
        return len3(d_pos);
    }
    let r = (dot3(d_pos, d_back) / d_back_sq).clamp(0.0, ORBIT_MAX_RADIUS);
    len3([d_pos[0] - r * d_back[0], d_pos[1] - r * d_back[1], d_pos[2] - r * d_back[2]])
}

/// The camera's speed, smoothed, and whether generation is paused for it.
#[derive(Default)]
pub(crate) struct Speed {
    last: Option<([f32; 3], [f32; 3], Instant)>,
    smoothed: f32,
    paused: bool,
    over: u32,
    calm: u32,
    /// Since the last report: the fastest smoothed speed, and frames seen
    /// and paused.
    peak: f32,
    seen: u64,
    held: u64,
}

impl Speed {
    /// The camera at `position` looking along unit `forward` at `now`: whether
    /// this frame is shown as it is for pivot speed over `threshold`.
    pub(crate) fn observe(&mut self, position: [f32; 3], forward: [f32; 3], now: Instant, threshold: f32) -> bool {
        let mut instant_speed = 0.0;
        let mut holding_spin = false;
        let mut valid_sample = false;
        if let Some((at, prev_fwd, then)) = self.last.replace((position, forward, now)) {
            let dt = now.saturating_duration_since(then);
            let d_pos = [position[0] - at[0], position[1] - at[1], position[2] - at[2]];
            let moved = len3(d_pos);
            if dt > GAP {
                self.smoothed = 0.0;
                self.over = 0;
            } else if moved <= JUMP && !dt.is_zero() {
                valid_sample = true;
                let dt_s = dt.as_secs_f32().max(1e-3);
                // `camera_back = -forward`, so `cur_back - prev_back = prev_fwd - forward`.
                let d_back = [prev_fwd[0] - forward[0], prev_fwd[1] - forward[1], prev_fwd[2] - forward[2]];
                let d_back_sq = dot3(d_back, d_back);
                let turn_rate = d_back_sq.sqrt() / dt_s;
                let linear_moved = pivot_displacement(d_pos, d_back, d_back_sq);
                instant_speed = linear_moved / dt_s;
                if self.paused && turn_rate > SPIN_CHORD_PER_SEC && moved > threshold * RESUME_SHARE * dt_s {
                    // Already driving fast: hold pause state through fast mouse spins so
                    // projecting out `d_back` cannot transiently unpause mid-turn.
                    holding_spin = true;
                } else {
                    self.smoothed += ALPHA * (instant_speed - self.smoothed);
                }
            } else {
                self.over = 0;
            }
        }
        if !holding_spin && valid_sample {
            if self.smoothed > threshold && instant_speed > threshold {
                self.over = self.over.saturating_add(1);
                if self.over >= ENTER_HOLD {
                    self.paused = true;
                    self.calm = 0;
                }
            } else {
                self.over = self.over.saturating_sub(1);
            }
        }
        if self.paused {
            if holding_spin {
                self.calm = 0;
            } else if self.smoothed < threshold * RESUME_SHARE {
                self.calm += 1;
                if self.calm >= HOLD {
                    self.paused = false;
                    self.calm = 0;
                }
            } else {
                self.calm = 0;
            }
        }
        self.peak = self.peak.max(self.smoothed);
        self.seen += 1;
        self.held += u64::from(self.paused);
        self.paused
    }

    /// The fastest speed and the share of frames paused since the last
    /// call, if any frame was seen.
    pub(crate) fn take_report(&mut self) -> Option<(f32, f32)> {
        if self.seen == 0 {
            return None;
        }
        let report = (self.peak, self.held as f32 / self.seen as f32);
        (self.peak, self.seen, self.held) = (0.0, 0, 0);
        Some(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FWD_X: [f32; 3] = [1.0, 0.0, 0.0];

    fn orbit_pose(pivot: [f32; 3], yaw: f32, radius: f32) -> ([f32; 3], [f32; 3]) {
        let fwd = [yaw.cos(), yaw.sin(), 0.0];
        let pos = [pivot[0] - radius * fwd[0], pivot[1] - radius * fwd[1], pivot[2]];
        (pos, fwd)
    }

    /// Drives `s` at `speed` units a second for `frames` frames of 1/60 s
    /// along x, from `x` at `t`: whether each was paused.
    fn drive(s: &mut Speed, speed: f32, frames: u32, x: &mut f32, t: &mut Instant) -> Vec<bool> {
        let step = Duration::from_micros(16_667);
        (0..frames)
            .map(|_| {
                *x += speed * step.as_secs_f32();
                *t += step;
                s.observe([*x, 0.0, 0.0], FWD_X, *t, 10.0)
            })
            .collect()
    }

    #[test]
    fn walking_is_never_paused() {
        let (mut s, mut x, mut t) = (Speed::default(), 0.0, Instant::now());
        assert!(drive(&mut s, 6.0, 300, &mut x, &mut t).iter().all(|p| !p));
    }

    #[test]
    fn orbiting_in_place_never_pauses() {
        let mut s = Speed::default();
        let mut t = Instant::now();
        let step = Duration::from_millis(33); // ~30 fps
        // Single-frame 180-degree snap at 3.5 m radius (~212 m/s raw).
        let (p0, f0) = orbit_pose([0.0; 3], 0.0, 3.5);
        let (p1, f1) = orbit_pose([0.0; 3], std::f32::consts::PI, 3.5);
        assert!(!s.observe(p0, f0, t, 10.0));
        t += step;
        assert!(!s.observe(p1, f1, t, 10.0));
        // Continuous violent mouse whipping at 6.0 m radius (~150 m/s raw).
        let (peak_snap, paused_snap) = s.take_report().unwrap();
        assert!(peak_snap < 0.05, "expected near-zero snap peak, got {peak_snap}");
        assert_eq!(paused_snap, 0.0);
        let mut s2 = Speed::default();
        let mut yaw = 0.0_f32;
        let (p0, f0) = orbit_pose([0.0; 3], yaw, 6.0);
        assert!(!s2.observe(p0, f0, t, 10.0));
        for _ in 0..240 {
            t += step;
            yaw += 0.9;
            let (pos, fwd) = orbit_pose([0.0; 3], yaw, 6.0);
            assert!(!s2.observe(pos, fwd, t, 10.0));
        }
        let (peak, paused) = s2.take_report().unwrap();
        assert!(peak < 0.05, "expected near-zero pivot peak, got {peak}");
        assert_eq!(paused, 0.0);
    }

    #[test]
    fn sprinting_or_slow_driving_while_orbiting_never_pauses() {
        let mut s = Speed::default();
        let mut t = Instant::now();
        let step = Duration::from_millis(33);
        let mut x = 0.0_f32;
        let mut yaw = 0.0_f32;
        for i in 0..240 {
            t += step;
            x += 8.0 * step.as_secs_f32(); // 29 km/h slow car / fast sprint
            yaw += if (i / 4) % 2 == 0 { 0.8 } else { -0.8 };
            let (pos, fwd) = orbit_pose([x, 0.0, 0.0], yaw, 4.5);
            assert!(!s.observe(pos, fwd, t, 10.0));
        }
    }

    #[test]
    fn wall_bounce_radius_spike_never_pauses() {
        let mut s = Speed::default();
        let mut t = Instant::now();
        let step = Duration::from_millis(16);
        assert!(!s.observe([0.0, 0.0, 0.0], FWD_X, t, 10.0));
        t += step;
        // 1-frame 4 m camera pop-out with no rotation (250 m/s raw).
        assert!(!s.observe([-4.0, 0.0, 0.0], FWD_X, t, 10.0));
        for _ in 0..60 {
            t += step;
            assert!(!s.observe([-4.0, 0.0, 0.0], FWD_X, t, 10.0));
        }
    }

    #[test]
    fn driving_pauses_and_stopping_resumes_after_the_hold() {
        let (mut s, mut x, mut t) = (Speed::default(), 0.0, Instant::now());
        let fast = drive(&mut s, 20.0, 60, &mut x, &mut t);
        assert!(!fast[0]);
        assert!(*fast.last().unwrap());
        // Slowing just under the threshold keeps it paused.
        assert!(drive(&mut s, 9.0, 60, &mut x, &mut t).iter().all(|p| *p));
        // Stopped: resumes, but not at once.
        let stopped = drive(&mut s, 0.0, 60, &mut x, &mut t);
        assert!(stopped[0]);
        assert!(!*stopped.last().unwrap());
    }

    #[test]
    fn orbiting_while_driving_fast_stays_paused() {
        let (mut s, mut x, mut t) = (Speed::default(), 0.0, Instant::now());
        let fast = drive(&mut s, 20.0, 30, &mut x, &mut t);
        assert!(*fast.last().unwrap());
        let step = Duration::from_millis(33);
        let mut yaw = 0.0_f32;
        for _ in 0..90 {
            t += step;
            x += 20.0 * step.as_secs_f32();
            yaw += 0.9;
            let (pos, fwd) = orbit_pose([x, 0.0, 0.0], yaw, 4.5);
            assert!(s.observe(pos, fwd, t, 10.0));
        }
    }

    #[test]
    fn driving_in_a_curve_still_pauses() {
        let mut s = Speed::default();
        let mut t = Instant::now();
        let step = Duration::from_micros(16_667);
        let mut pivot = [0.0_f32; 3];
        let mut yaw = 0.0_f32;
        let mut paused = false;
        for _ in 0..60 {
            t += step;
            let dt = step.as_secs_f32();
            yaw += 0.5 * dt;
            pivot[0] += 20.0 * yaw.cos() * dt;
            pivot[1] += 20.0 * yaw.sin() * dt;
            let (pos, fwd) = orbit_pose(pivot, yaw, 4.5);
            paused = s.observe(pos, fwd, t, 10.0);
        }
        assert!(paused);
    }

    #[test]
    fn a_jump_or_a_gap_is_no_speed() {
        let mut s = Speed::default();
        let t = Instant::now();
        s.observe([0.0; 3], FWD_X, t, 10.0);
        assert!(!s.observe([500.0, 0.0, 0.0], FWD_X, t + Duration::from_millis(16), 10.0));
        assert!(!s.observe([520.0, 0.0, 0.0], FWD_X, t + Duration::from_secs(2), 10.0));
    }

    #[test]
    fn the_switch() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("on"), Some(DEFAULT_THRESHOLD));
        assert_eq!(parse("0"), None);
        assert_eq!(parse("off"), None);
        assert_eq!(parse("15"), Some(15.0));
        assert_eq!(parse("-3"), None);
    }
}
