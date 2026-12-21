//! Software animations for the PT14-51's `05AF:766A-766E` keyboard (issue #76).
//!
//! That keyboard shows a solid colour and Off through the per-key frame, but the native effect
//! sequence (`08 02 <effect>`) leaves it in per-key mode: every click darkens one more seventh
//! of the keys, as if the effect bytes were key data. So its animations are drawn here, one
//! per-key frame at a time, using nothing but the frame already confirmed on that keyboard
//! (`sunrex::direct_frame_slots`).
//!
//! The frames are slow by nature (about eight reports and three pauses each), so the rate is
//! capped at [`FRAME_INTERVAL`], a handful a second. A write that fails twice in a row is
//! retried once; three failures in a row end the animation and put the solid colour up instead.
//!
//! This module has no device access: [`run`] takes the writer, the clock and the stop flag, so
//! the loop is tested without hardware. `magic_rgb` owns the one running animation
//! ([`Runner`]) and the gate that decides whether this keyboard gets any.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use predator_sense_protocol::sunrex::{self, DirectFrame, MAX_VALID_SLOT};

/// The shortest time between two frames. One frame costs about 50 ms of pauses on its own, so
/// this keeps the thread asleep most of the time.
pub const FRAME_INTERVAL: Duration = Duration::from_millis(150);

/// Failed frames in a row after which the animation gives up and shows the solid colour.
pub const MAX_FAILURES_IN_A_ROW: u32 = 3;

/// Key slots per keyboard column. The official app's key table for the Triton keyboards counts
/// them up the columns, six to a column (`left_ctrl` 0, `left_shift` 1 ... `Esc` 5, then the
/// next column from 6): `column = slot / 6`. Taken from the app's table, not yet checked on a
/// PT14-51.
pub const SLOTS_PER_COLUMN: usize = 6;
const COLUMNS: usize = MAX_VALID_SLOT / SLOTS_PER_COLUMN + 1;

/// The effects drawn here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Breathing,
    Wave,
}

/// What an animation shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    pub look: Look,
    pub color: (u8, u8, u8),
    /// 0-100, the terminator's brightness.
    pub brightness_pct: u8,
    /// The page's 0..=9, higher is faster.
    pub speed: u8,
    pub reverse: bool,
}

/// The seconds one cycle takes at `speed` (0 slowest .. 9 fastest).
fn period(look: Look, speed: u8) -> f64 {
    let speed = f64::from(speed.min(9));
    match look {
        Look::Breathing => 8.0 - 0.65 * speed,
        Look::Wave => 7.0 - 0.55 * speed,
    }
}

/// How lit a key of column `column` is at time `t`, 0..=1.
fn level(params: &Params, t: f64, column: usize) -> f64 {
    let cycle = t / period(params.look, params.speed);
    match params.look {
        Look::Breathing => {
            let wave = 0.5 - 0.5 * (std::f64::consts::TAU * cycle).cos();
            0.06 + 0.94 * wave
        }
        Look::Wave => {
            let direction = if params.reverse { -1.0 } else { 1.0 };
            let position = column as f64 / COLUMNS as f64;
            let wave = 0.5 + 0.5 * (std::f64::consts::TAU * (position - direction * cycle)).cos();
            0.12 + 0.88 * wave
        }
    }
}

fn scaled(color: (u8, u8, u8), level: f64) -> (u8, u8, u8) {
    let one = |channel: u8| (f64::from(channel) * level).round().clamp(0.0, 255.0) as u8;
    (one(color.0), one(color.1), one(color.2))
}

/// The colour of every key slot at time `t` seconds into the animation.
pub fn slots_at(params: &Params, t: f64) -> Vec<(u8, u8, u8)> {
    (0..=MAX_VALID_SLOT)
        .map(|slot| scaled(params.color, level(params, t, slot / SLOTS_PER_COLUMN)))
        .collect()
}

/// The whole frame at time `t`.
pub fn frame_at(params: &Params, t: f64) -> DirectFrame {
    sunrex::direct_frame_slots(&slots_at(params, t), params.brightness_pct)
}

/// The solid colour the animation falls back to, and settles on when it is stopped for good.
pub fn still_frame(params: &Params) -> DirectFrame {
    sunrex::direct_frame(params.color, params.brightness_pct)
}

/// How [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Asked to stop. Whether the solid colour was put up is the caller's call.
    Stopped,
    /// The frame kept failing: the solid colour was tried, and this is whether it landed.
    FellBack { still_landed: bool },
}

/// Draws frames until `stop()` says so or the writer keeps failing. `now` is seconds on any
/// monotonic clock; `sleep` waits. The first frame is drawn at once.
pub fn run(
    params: &Params,
    mut write: impl FnMut(&DirectFrame) -> Result<(), String>,
    mut stop: impl FnMut() -> bool,
    mut now: impl FnMut() -> f64,
    mut sleep: impl FnMut(Duration),
    mut log: impl FnMut(&str),
) -> Outcome {
    let start = now();
    let mut failures = 0u32;
    while !stop() {
        let began = now();
        match write(&frame_at(params, began - start)) {
            Ok(()) => failures = 0,
            Err(error) => {
                failures += 1;
                if failures >= MAX_FAILURES_IN_A_ROW {
                    log(&format!(
                        "software animation stopped after {failures} failed frames in a row \
                         ({error}); showing the solid colour"
                    ));
                    let still_landed = write(&still_frame(params)).is_ok();
                    return Outcome::FellBack { still_landed };
                }
            }
        }
        let spent = Duration::from_secs_f64((now() - began).max(0.0));
        sleep(FRAME_INTERVAL.saturating_sub(spent));
    }
    Outcome::Stopped
}

/// The one animation that may be running, and how to end it.
struct Running {
    stop: Arc<AtomicBool>,
    /// Put the solid colour up after stopping (the app is closing, or the keyboard is going
    /// dark by itself), instead of leaving the last frame.
    settle: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// Owns the animation thread. At most one runs; starting one ends the other first.
pub struct Runner {
    running: Mutex<Option<Running>>,
    /// Held across `start`, so two starts cannot both pass the stop and leave one thread
    /// that nothing can end.
    starting: Mutex<()>,
}

impl Runner {
    pub const fn new() -> Self {
        Self { running: Mutex::new(None), starting: Mutex::new(()) }
    }

    pub fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|running| !running.thread.is_finished())
    }

    /// Ends the animation and waits for its thread, so that nothing it wrote is still in
    /// flight when the caller writes next. A no-op when none runs. With `settle` the solid
    /// colour goes up first.
    pub fn stop(&self, settle: bool) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(running) = running {
            running.settle.store(settle, Ordering::SeqCst);
            running.stop.store(true, Ordering::SeqCst);
            let _ = running.thread.join();
        }
    }

    /// Starts `params` on a thread, after ending any other. `write` is the keyboard's frame
    /// writer, and `log` receives the one line a failure leaves.
    pub fn start(
        &self,
        params: Params,
        write: impl FnMut(&DirectFrame) -> Result<(), String> + Send + 'static,
        log: impl FnMut(&str) + Send + 'static,
    ) {
        let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        self.stop(false);
        let stop = Arc::new(AtomicBool::new(false));
        let settle = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, settle) = (stop.clone(), settle.clone());
            let spawned = std::thread::Builder::new()
                .name("sunrex-soft-effect".into())
                .spawn(move || {
                    let mut write = write;
                    let began = Instant::now();
                    let outcome = run(
                        &params,
                        |frame| write(frame),
                        || stop.load(Ordering::SeqCst),
                        || began.elapsed().as_secs_f64(),
                        std::thread::sleep,
                        log,
                    );
                    if outcome == Outcome::Stopped && settle.load(Ordering::SeqCst) {
                        let _ = write(&still_frame(&params));
                    }
                });
            match spawned {
                Ok(thread) => thread,
                Err(_) => return,
            }
        };
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Running { stop, settle, thread });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn params(look: Look) -> Params {
        Params { look, color: (200, 100, 50), brightness_pct: 80, speed: 5, reverse: false }
    }

    #[test]
    fn a_frame_lights_only_the_keys_and_never_exceeds_the_colour() {
        for look in [Look::Breathing, Look::Wave] {
            for step in 0..40 {
                let slots = slots_at(&params(look), f64::from(step) * 0.37);
                assert_eq!(slots.len(), MAX_VALID_SLOT + 1);
                for (r, g, b) in slots {
                    assert!(r <= 200 && g <= 100 && b <= 50);
                }
            }
        }
    }

    #[test]
    fn breathing_moves_every_key_together_between_dim_and_full() {
        let p = params(Look::Breathing);
        let half = period(Look::Breathing, 5) / 2.0;
        let dim = slots_at(&p, 0.0);
        let full = slots_at(&p, half);
        assert!(dim.iter().all(|c| *c == dim[0]));
        assert!(full.iter().all(|c| *c == full[0]));
        assert!(dim[0].0 < 20, "starts dark: {dim:?}");
        assert!(full[0].0 >= 198, "peaks at the colour: {full:?}");
    }

    #[test]
    fn wave_differs_across_columns_and_one_column_shares_a_level() {
        let slots = slots_at(&params(Look::Wave), 0.0);
        assert!(slots[0] != slots[SLOTS_PER_COLUMN * 8]);
        for column in 0..COLUMNS {
            let first = column * SLOTS_PER_COLUMN;
            let last = (first + SLOTS_PER_COLUMN - 1).min(MAX_VALID_SLOT);
            assert!(slots[first..=last].iter().all(|c| *c == slots[first]));
        }
    }

    #[test]
    fn reverse_runs_the_wave_the_other_way() {
        let forward = params(Look::Wave);
        let reverse = Params { reverse: true, ..forward };
        let t = period(Look::Wave, 5) / 7.0;
        assert_ne!(slots_at(&forward, t), slots_at(&reverse, t));
        // mirrored in time: forward at t is reverse at -t
        assert_eq!(slots_at(&forward, t), slots_at(&reverse, -t));
    }

    #[test]
    fn a_faster_speed_is_a_shorter_cycle() {
        for look in [Look::Breathing, Look::Wave] {
            assert!(period(look, 9) < period(look, 0));
            assert!(period(look, 9) > 1.0);
        }
        assert_eq!(period(Look::Wave, 200), period(Look::Wave, 9));
    }

    #[test]
    fn brightness_goes_to_the_terminator_and_the_still_frame_is_the_plain_one() {
        let p = params(Look::Wave);
        assert_eq!(frame_at(&p, 1.0).terminator, still_frame(&p).terminator);
        assert_eq!(still_frame(&p), sunrex::direct_frame(p.color, 80));
    }

    /// A fake clock that moves only when the loop sleeps, plus a counter of frames.
    fn drive(
        p: Params,
        frames_wanted: usize,
        fail_from: Option<usize>,
    ) -> (Outcome, Vec<DirectFrame>, Vec<Duration>, Vec<String>) {
        let written = RefCell::new(Vec::new());
        let slept = RefCell::new(Vec::new());
        let logged = RefCell::new(Vec::new());
        let clock = RefCell::new(0.0f64);
        let attempts = RefCell::new(0usize);
        let outcome = run(
            &p,
            |frame| {
                let n = {
                    let mut attempts = attempts.borrow_mut();
                    *attempts += 1;
                    *attempts
                };
                if fail_from.is_some_and(|from| n >= from && n < from + 3) {
                    return Err("EIO".into());
                }
                written.borrow_mut().push(frame.clone());
                Ok(())
            },
            || written.borrow().len() >= frames_wanted,
            || *clock.borrow(),
            |d| {
                *clock.borrow_mut() += d.as_secs_f64();
                slept.borrow_mut().push(d);
            },
            |line| logged.borrow_mut().push(line.to_string()),
        );
        (outcome, written.into_inner(), slept.into_inner(), logged.into_inner())
    }

    #[test]
    fn the_loop_draws_changing_frames_at_the_capped_rate() {
        let (outcome, frames, slept, logged) = drive(params(Look::Wave), 6, None);
        assert_eq!(outcome, Outcome::Stopped);
        assert_eq!(frames.len(), 6);
        assert!(frames.windows(2).all(|pair| pair[0].leds != pair[1].leds));
        assert!(slept.iter().all(|d| *d == FRAME_INTERVAL));
        assert!(logged.is_empty());
    }

    #[test]
    fn a_stop_requested_up_front_draws_nothing() {
        let (outcome, frames, _, _) = drive(params(Look::Breathing), 0, None);
        assert_eq!(outcome, Outcome::Stopped);
        assert!(frames.is_empty());
    }

    #[test]
    fn one_or_two_failed_frames_do_not_end_the_animation() {
        // attempts 2 and 3 fail, then they succeed again
        let (outcome, frames, _, logged) = {
            let written = RefCell::new(0usize);
            let attempts = RefCell::new(0usize);
            let outcome = run(
                &params(Look::Wave),
                |_| {
                    *attempts.borrow_mut() += 1;
                    let n = *attempts.borrow();
                    if n == 2 || n == 3 {
                        Err("EIO".to_string())
                    } else {
                        *written.borrow_mut() += 1;
                        Ok(())
                    }
                },
                || *written.borrow() >= 4,
                || 0.0,
                |_| {},
                |_| {},
            );
            (outcome, written.into_inner(), (), Vec::<String>::new())
        };
        let _ = logged;
        assert_eq!(outcome, Outcome::Stopped);
        assert_eq!(frames, 4);
    }

    #[test]
    fn three_failures_in_a_row_fall_back_to_the_solid_colour_once() {
        let p = params(Look::Wave);
        let still_sent = RefCell::new(Vec::new());
        let attempts = RefCell::new(0usize);
        let logged = RefCell::new(Vec::new());
        let outcome = run(
            &p,
            |frame| {
                *attempts.borrow_mut() += 1;
                if *attempts.borrow() <= 3 {
                    Err("EIO".to_string())
                } else {
                    still_sent.borrow_mut().push(frame.clone());
                    Ok(())
                }
            },
            || false,
            || 0.0,
            |_| {},
            |line| logged.borrow_mut().push(line.to_string()),
        );
        assert_eq!(outcome, Outcome::FellBack { still_landed: true });
        assert_eq!(*still_sent.borrow(), vec![still_frame(&p)]);
        assert_eq!(logged.borrow().len(), 1, "one log line, not one per frame");
        // and the fallback itself failing is reported, not hidden
        let outcome = run(&p, |_| Err("EIO".to_string()), || false, || 0.0, |_| {}, |_| {});
        assert_eq!(outcome, Outcome::FellBack { still_landed: false });
    }

    #[test]
    fn the_runner_stops_cleanly_and_settles_on_the_solid_colour() {
        let sent = Arc::new(Mutex::new(Vec::<DirectFrame>::new()));
        let runner = Runner::new();
        let p = params(Look::Breathing);
        {
            let sent = sent.clone();
            runner.start(
                p,
                move |frame| {
                    sent.lock().unwrap().push(frame.clone());
                    Ok(())
                },
                |_| {},
            );
        }
        while sent.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(runner.is_running());
        runner.stop(true);
        assert!(!runner.is_running());
        let count = sent.lock().unwrap().len();
        assert_eq!(sent.lock().unwrap().last().unwrap(), &still_frame(&p));
        std::thread::sleep(FRAME_INTERVAL * 2);
        assert_eq!(sent.lock().unwrap().len(), count, "nothing is written after stop");
        // stopping again, and without an animation, is harmless
        runner.stop(true);
    }

    #[test]
    fn starting_a_second_animation_ends_the_first_without_settling() {
        let first = Arc::new(Mutex::new(Vec::<DirectFrame>::new()));
        let second = Arc::new(Mutex::new(0usize));
        let runner = Runner::new();
        {
            let first = first.clone();
            runner.start(
                params(Look::Breathing),
                move |frame| {
                    first.lock().unwrap().push(frame.clone());
                    Ok(())
                },
                |_| {},
            );
        }
        while first.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let second = second.clone();
            runner.start(
                params(Look::Wave),
                move |_| {
                    *second.lock().unwrap() += 1;
                    Ok(())
                },
                |_| {},
            );
        }
        let after_switch = first.lock().unwrap().len();
        std::thread::sleep(FRAME_INTERVAL * 2);
        assert_eq!(first.lock().unwrap().len(), after_switch, "the first one is gone");
        assert!(*second.lock().unwrap() >= 1);
        runner.stop(false);
    }
}
