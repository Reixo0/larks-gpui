//! A mouse wheel turns in notches. With [`Window::set_smooth_wheel`] a notch
//! is not a jump: its distance is handed out over the next frames, most of it
//! at once and the rest ever more slowly. Notches that follow add to what is
//! left, so a fast turn is one long glide.
//!
//! Touchpads and fingers are not touched; they are smooth already.

use crate::{App, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, Window, point};
use std::time::{Duration, Instant};

/// How long the way left takes to shrink to a third.
const SETTLE: Duration = Duration::from_millis(45);

/// The first step comes with the notch itself, as if a frame had passed.
const FIRST: Duration = Duration::from_millis(8);

/// What is left when the glide ends, in lines.
const REST: f32 = 0.02;

#[derive(Default)]
pub(crate) struct WheelGlide {
    enabled: bool,
    /// Whether the event being dispatched is a step of the glide.
    stepping: bool,
    going: Option<Going>,
}

struct Going {
    event: ScrollEvent,
    left: Point<f32>,
    stepped: Instant,
}

impl WheelGlide {
    /// Takes a notch. The step to make now, and whether frames must follow.
    fn turn(&mut self, event: &ScrollEvent, lines: Point<f32>, now: Instant) -> bool {
        let running = self.going.take();
        let scheduled = running.is_some();
        let mut left = lines;
        if let Some(running) = running {
            // The other way round starts afresh.
            if running.left.x * lines.x >= 0. && running.left.y * lines.y >= 0. {
                left = point(left.x + running.left.x, left.y + running.left.y);
            }
        }
        self.going = Some(Going {
            event: event.clone(),
            left,
            stepped: now.checked_sub(FIRST).unwrap_or(now),
        });
        !scheduled
    }

    /// The part of the way due at `now`.
    fn step(&mut self, now: Instant) -> Option<ScrollEvent> {
        let going = self.going.as_mut()?;
        let passed = now.saturating_duration_since(going.stepped).as_secs_f32();
        going.stepped = now;
        let share = 1. - (-passed / SETTLE.as_secs_f32()).exp();
        let after = point(going.left.x * (1. - share), going.left.y * (1. - share));
        let ended = after.x.abs() < REST && after.y.abs() < REST;
        let step = if ended {
            going.left
        } else {
            point(going.left.x - after.x, going.left.y - after.y)
        };
        going.left = after;
        let mut event = going.event.clone();
        event.delta = ScrollDelta::Lines(step);
        if ended {
            self.going = None;
        }
        Some(event)
    }
}

impl Window {
    /// Whether a mouse wheel's notches glide instead of jumping.
    pub fn set_smooth_wheel(&mut self, smooth: bool) {
        self.wheel.enabled = smooth;
        if !smooth {
            self.wheel.going = None;
        }
    }

    /// Takes `event` over when it is a notch to glide; anything else that
    /// presses, types or scrolls ends the glide under way.
    pub(crate) fn glide_wheel(&mut self, event: &PlatformInput, cx: &mut App) -> bool {
        if self.wheel.stepping {
            return false;
        }
        match event {
            PlatformInput::Scroll(scroll) => {
                if let ScrollDelta::Lines(lines) = scroll.delta
                    && self.wheel.enabled
                    && !scroll.modifiers.control
                    && !scroll.modifiers.platform
                {
                    if self.wheel.turn(scroll, lines, Instant::now()) {
                        self.schedule_wheel_step();
                    }
                    self.step_wheel(cx);
                    return true;
                }
                self.wheel.going = None;
            }
            PlatformInput::MouseDown(_) | PlatformInput::KeyDown(_) | PlatformInput::Touch(_) => {
                self.wheel.going = None;
            }
            _ => {}
        }
        false
    }

    fn step_wheel(&mut self, cx: &mut App) {
        let Some(event) = self.wheel.step(Instant::now()) else {
            return;
        };
        // It goes on where the wheel was turned, wherever the pointer is now.
        let pointer: Point<Pixels> = self.mouse_position;
        let modifiers = self.modifiers;
        let first = event.position == pointer;
        self.fling_step_moved = None;
        self.wheel.stepping = true;
        self.dispatch_unzoomed_event(PlatformInput::Scroll(event), cx);
        self.wheel.stepping = false;
        if !first {
            self.point_at(pointer);
        }
        self.modifiers = modifiers;
        // At the end of the content nothing is left to glide.
        if self.fling_step_moved == Some(false) {
            self.wheel.going = None;
        }
    }

    fn schedule_wheel_step(&mut self) {
        self.on_next_frame(|window, cx| {
            window.step_wheel(cx);
            if window.wheel.going.is_some() {
                window.schedule_wheel_step();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notch(lines: f32) -> ScrollEvent {
        ScrollEvent {
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        }
    }

    fn turn(glide: &mut WheelGlide, lines: f32, now: Instant) -> bool {
        glide.turn(&notch(lines), point(0., lines), now)
    }

    fn y(event: &ScrollEvent) -> f32 {
        match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(_) => unreachable!(),
        }
    }

    fn run(glide: &mut WheelGlide, mut now: Instant) -> (Vec<f32>, Instant) {
        let mut steps = Vec::new();
        while let Some(event) = glide.step(now) {
            steps.push(y(&event));
            now += Duration::from_millis(7);
        }
        (steps, now)
    }

    #[test]
    fn a_notch_goes_all_its_way_and_ever_more_slowly() {
        let mut glide = WheelGlide::default();
        let start = Instant::now();
        assert!(turn(&mut glide, -3., start));
        let (steps, end) = run(&mut glide, start);
        assert!((steps.iter().sum::<f32>() + 3.).abs() < 1e-3);
        assert!(steps.windows(2).rev().skip(1).all(|pair| pair[0] < pair[1]));
        assert!(end - start < Duration::from_millis(300));
    }

    #[test]
    fn notches_add_up_without_a_second_frame_loop() {
        let mut glide = WheelGlide::default();
        let start = Instant::now();
        assert!(turn(&mut glide, -3., start));
        let first = y(&glide.step(start).unwrap());
        assert!(!turn(&mut glide, -3., start));
        let (steps, _) = run(&mut glide, start);
        assert!((first + steps.iter().sum::<f32>() + 6.).abs() < 1e-3);
    }

    #[test]
    fn turning_back_drops_what_was_left() {
        let mut glide = WheelGlide::default();
        let start = Instant::now();
        turn(&mut glide, -3., start);
        glide.step(start);
        turn(&mut glide, 3., start);
        let (steps, _) = run(&mut glide, start);
        assert!((steps.iter().sum::<f32>() - 3.).abs() < 1e-3);
    }
}
