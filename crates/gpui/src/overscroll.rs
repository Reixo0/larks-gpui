//! The stretch of content pulled past its end, as Android 12 and later show
//! it: the content of a vertical scroll view or list stretches away from
//! the edge under the finger, and springs back when let go. A fling that
//! meets the end stretches it by its speed.
//!
//! The spring and the intensities are those of AOSP's `EdgeEffect`, and the
//! curve is that of its `StretchEffect` shader (both Apache-2.0). Android
//! stretches a picture of the content; here each primitive is moved and
//! resized along the same curve as it enters the scene, so nothing is drawn
//! off screen and the content stays sharp.

use crate::{Bounds, ContentMask, Pixels, ScaledPixels, ScrollEvent, ScrollSource, TouchPhase, Window};
use std::{cell::RefCell, rc::Rc, time::Instant};

const NATURAL_FREQUENCY: f64 = 24.657;
const DAMPING_RATIO: f64 = 0.98;
/// How much of a fling's speed the spring takes.
const ABSORB_VELOCITY: f32 = 13.;
const LINEAR_INTENSITY: f32 = 0.016;
const EXPONENTIAL_INTENSITY: f32 = 0.016;
const EXPONENTIAL_DISTANCE: f32 = 0.33;
/// Under this speed and distance, in device pixels, the spring's slow end is
/// replaced by a straight way home.
const LINEAR_VELOCITY: f32 = 200.;
const LINEAR_DISTANCE: f32 = 8.;
const VELOCITY_THRESHOLD: f32 = 0.01;
const DISTANCE_THRESHOLD: f32 = 0.001;
/// How much stronger the stretch is at the edge than at the far end.
const INTERPOLATION: f32 = 0.7;

/// The end of the content being pulled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
}

/// How far a scroll view's content is pulled past an end.
#[derive(Default)]
pub(crate) struct Overscroll {
    edge: Option<Edge>,
    /// In heights of the view, 0 to 1.
    distance: f32,
    /// Device pixels per second, outwards.
    velocity: f32,
    /// A finger holds it.
    held: bool,
    /// When the spring last moved.
    moved_at: Option<Instant>,
}

/// What a scroll event means to the stretch.
#[derive(Clone, Copy)]
pub(crate) struct Push {
    touch: bool,
    /// The speed of the fling it is a step of, in device pixels per second;
    /// none while a finger moves the content, up to the pan's last step.
    fling: Option<f32>,
    ended: bool,
    now: Instant,
}

impl Push {
    pub(crate) fn of(event: &ScrollEvent, window: &Window) -> Self {
        let now = Instant::now();
        Self {
            touch: event.source == ScrollSource::Touch,
            fling: window
                .touch_fling_speed(now)
                .filter(|_| event.touch_phase == TouchPhase::Moved)
                .map(|speed| speed * window.scale_factor()),
            ended: matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled),
            now,
        }
    }

    pub(crate) fn by_touch(self) -> bool {
        self.touch
    }
}

pub(crate) type SharedOverscroll = Rc<RefCell<Overscroll>>;

impl Overscroll {
    fn active(&self) -> bool {
        self.edge.is_some()
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    /// Takes a finger's movement back out of the stretch before anything
    /// scrolls; returns what is left of it.
    fn give_back(&mut self, delta: f32, height: f32) -> f32 {
        let inwards = match self.edge {
            Some(Edge::Top) => -delta,
            Some(Edge::Bottom) => delta,
            None => return delta,
        };
        if inwards <= 0. {
            return delta;
        }
        let taken = inwards.min(self.distance * height);
        self.distance -= taken / height;
        self.velocity = 0.;
        self.held = true;
        if self.distance <= f32::EPSILON {
            self.clear();
        }
        delta - taken * delta.signum()
    }

    /// Stretches by the part of a finger's movement nothing scrolled for.
    fn pull(&mut self, left: f32, height: f32) {
        let edge = if left > 0. { Edge::Top } else { Edge::Bottom };
        if self.edge != Some(edge) {
            self.clear();
            self.edge = Some(edge);
        }
        self.distance = (self.distance + left.abs() / height).min(1.);
        self.velocity = 0.;
        self.held = true;
    }

    /// Takes the speed, in device pixels per second, of a fling that met
    /// the end; positive moves the content down.
    fn absorb(&mut self, speed: f32, now: Instant) {
        let edge = if speed > 0. { Edge::Top } else { Edge::Bottom };
        if self.edge != Some(edge) {
            self.clear();
            self.edge = Some(edge);
        }
        self.held = false;
        self.velocity = speed.abs() * ABSORB_VELOCITY;
        self.moved_at = Some(now);
    }

    fn release(&mut self, now: Instant) {
        if self.held {
            self.held = false;
            self.velocity = 0.;
            self.moved_at = Some(now);
        }
    }

    /// Moves the spring to `now`; `height` in device pixels.
    fn step(&mut self, now: Instant, height: f32) {
        if self.held || !self.active() {
            return;
        }
        let since = self.moved_at.unwrap_or(now);
        let elapsed = now.saturating_duration_since(since).as_secs_f32();
        if elapsed < 0.001 {
            return;
        }
        self.moved_at = Some(now);
        let distance = self.distance * height;
        if self.velocity < 0. && self.velocity >= -LINEAR_VELOCITY && distance < LINEAR_DISTANCE {
            self.velocity = -LINEAR_VELOCITY;
            self.distance = (distance + self.velocity * elapsed) / height;
            if self.distance <= 0. {
                self.clear();
            }
            return;
        }
        let (elapsed, distance) = (f64::from(elapsed), f64::from(distance));
        let damped = NATURAL_FREQUENCY * (1. - DAMPING_RATIO * DAMPING_RATIO).sqrt();
        let decay = (-DAMPING_RATIO * NATURAL_FREQUENCY * elapsed).exp();
        let (sin, cos) = (damped * elapsed).sin_cos();
        let sin_part =
            (DAMPING_RATIO * NATURAL_FREQUENCY * distance + f64::from(self.velocity)) / damped;
        let next = decay * (distance * cos + sin_part * sin);
        let velocity = -next * NATURAL_FREQUENCY * DAMPING_RATIO
            + decay * damped * (sin_part * cos - distance * sin);
        self.distance = next as f32 / height;
        self.velocity = velocity as f32;
        if self.distance > 1. {
            self.distance = 1.;
            self.velocity = 0.;
        }
        let next = next as f32;
        if next < 0. || (self.velocity.abs() < VELOCITY_THRESHOLD && next < DISTANCE_THRESHOLD) {
            self.clear();
        }
    }

    fn intensity(&self) -> f32 {
        let scalar = std::f32::consts::E / EXPONENTIAL_DISTANCE;
        LINEAR_INTENSITY * self.distance
            + EXPONENTIAL_INTENSITY * (1. - (-self.distance * scalar).exp())
    }

    /// The stretch to paint content in `bounds` with, while there is one.
    fn stretch(&self, bounds: Bounds<ScaledPixels>, clip: Bounds<ScaledPixels>) -> Option<Stretch> {
        let edge = self.edge?;
        let height = bounds.size.height.0;
        (self.distance > 0. && height > 0.).then(|| Stretch {
            edge,
            top: bounds.origin.y.0,
            height,
            intensity: self.intensity(),
            clip,
        })
    }

    /// Takes one scroll event over a view `height` tall, moving `delta`
    /// down. `scroll` moves the content by what it is given and returns how
    /// much of that it could not move. Returns whether the stretch changed.
    pub(crate) fn scroll(
        this: &SharedOverscroll,
        push: Push,
        delta: Pixels,
        height: Pixels,
        scroll: impl FnOnce(Pixels) -> Pixels,
    ) -> bool {
        if !push.touch || height <= Pixels::ZERO {
            scroll(delta);
            return false;
        }
        let before = {
            let this = this.borrow();
            (this.edge, this.distance, this.held)
        };
        let height = f32::from(height);
        let mut delta = f32::from(delta);
        if push.fling.is_none() {
            delta = this.borrow_mut().give_back(delta, height);
        }
        let left = f32::from(scroll(Pixels(delta)));
        let mut this = this.borrow_mut();
        // Rounding aside, all of it scrolled.
        if left.abs() > 0.01 {
            match push.fling {
                Some(speed) => this.absorb(speed.copysign(left), push.now),
                None => this.pull(left, height),
            }
        }
        if push.ended {
            this.release(push.now);
        }
        before != (this.edge, this.distance, this.held)
    }

    /// Paints a scroll view's content in `f`, stretched while it is pulled,
    /// and asks for the next frame while the spring moves.
    pub(crate) fn paint(
        this: Option<&SharedOverscroll>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        f: impl FnOnce(&mut Window),
    ) {
        let Some(this) = this.filter(|this| this.borrow().active()) else {
            return f(window);
        };
        let scale = window.scale_factor();
        let bounds = bounds.scale(scale);
        let clip = window.content_mask().scale(scale).bounds;
        let (stretch, moving) = {
            let mut this = this.borrow_mut();
            this.step(Instant::now(), bounds.size.height.0);
            (this.stretch(bounds, clip), this.active() && !this.held)
        };
        if moving {
            window.request_animation_frame();
        }
        match stretch {
            Some(stretch) => window.with_stretch(stretch, f),
            None => f(window),
        }
    }
}

/// Where a pulled scroll view's content is painted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stretch {
    edge: Edge,
    top: f32,
    height: f32,
    intensity: f32,
    /// The clip the content is painted in, which stays where it is.
    clip: Bounds<ScaledPixels>,
}

impl Stretch {
    /// Where the stretch moves `y`: the shader's curve, which gives the
    /// place in the content shown at a place on the screen, solved for the
    /// place on the screen.
    pub(crate) fn y(&self, y: f32) -> f32 {
        let place = (y - self.top) / self.height;
        let moved = match self.edge {
            Edge::Top => self.from_edge(place),
            Edge::Bottom => 1. - self.from_edge(1. - place),
        };
        self.top + moved * self.height
    }

    /// The same in heights, from the pulled edge.
    fn from_edge(&self, place: f32) -> f32 {
        let strength = self.intensity;
        // What is above the edge is out of sight; it moves with it.
        if place <= 0. {
            return place;
        }
        let far = 1. / (1. + strength) - place;
        // Past the far end the content only moves along.
        if far <= 0. {
            return 1. - far;
        }
        1. - far * (1. + (1. - INTERPOLATION) * strength)
            / (1. - INTERPOLATION * strength * far)
    }

    pub(crate) fn bounds(&self, bounds: &mut Bounds<ScaledPixels>) {
        let top = self.y(bounds.origin.y.0);
        let bottom = self.y(bounds.origin.y.0 + bounds.size.height.0);
        bounds.origin.y = ScaledPixels(top);
        bounds.size.height = ScaledPixels(bottom - top);
    }

    /// Stretches a clip inside the content; the view's own edges stay.
    pub(crate) fn mask(&self, mask: &mut ContentMask<ScaledPixels>) {
        let clip = self.clip;
        let (top, bottom) = (mask.bounds.origin.y.0, mask.bounds.origin.y.0 + mask.bounds.size.height.0);
        let (clip_top, clip_bottom) = (clip.origin.y.0, clip.origin.y.0 + clip.size.height.0);
        let top = if top <= clip_top { top } else { self.y(top).max(clip_top) };
        let bottom = if bottom >= clip_bottom {
            bottom
        } else {
            self.y(bottom).min(clip_bottom)
        };
        mask.bounds.origin.y = ScaledPixels(top);
        mask.bounds.size.height = ScaledPixels((bottom - top).max(0.));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};
    use std::time::Duration;

    const HEIGHT: f32 = 2000.;

    fn finger(ended: bool) -> Push {
        Push { touch: true, fling: None, ended, now: Instant::now() }
    }

    fn view(scroll: &SharedOverscroll) -> Stretch {
        let bounds = Bounds {
            origin: point(ScaledPixels(0.), ScaledPixels(100.)),
            size: size(ScaledPixels(500.), ScaledPixels(HEIGHT)),
        };
        scroll.borrow().stretch(bounds, bounds).expect("stretched")
    }

    #[test]
    fn a_pull_stretches_and_moving_back_takes_it_out_before_scrolling() {
        let this = SharedOverscroll::default();
        assert!(Overscroll::scroll(&this, finger(false), Pixels(300.), Pixels(HEIGHT), |delta| delta));
        assert_eq!(this.borrow().edge, Some(Edge::Top));
        assert!((this.borrow().distance - 0.15).abs() < 1e-5);
        let mut scrolled = None;
        Overscroll::scroll(&this, finger(false), Pixels(-400.), Pixels(HEIGHT), |delta| {
            scrolled = Some(delta);
            Pixels(0.)
        });
        assert!((f32::from(scrolled.unwrap()) + 100.).abs() < 0.01);
        assert!(!this.borrow().active());
    }

    #[test]
    fn scrolling_alone_does_not_stretch() {
        let this = SharedOverscroll::default();
        assert!(!Overscroll::scroll(&this, finger(false), Pixels(-50.), Pixels(HEIGHT), |_| Pixels(0.)));
        assert!(!this.borrow().active());
        let wheel = Push { touch: false, ..finger(false) };
        assert!(!Overscroll::scroll(&this, wheel, Pixels(50.), Pixels(HEIGHT), |delta| delta));
        assert!(!this.borrow().active());
    }

    #[test]
    fn a_released_pull_springs_back_to_rest() {
        let this = SharedOverscroll::default();
        Overscroll::scroll(&this, finger(true), Pixels(-500.), Pixels(HEIGHT), |delta| delta);
        let mut this = this.borrow_mut();
        assert_eq!(this.edge, Some(Edge::Bottom));
        let start = this.moved_at.unwrap();
        let mut last = this.distance;
        for frame in 1..=200 {
            this.step(start + Duration::from_millis(7 * frame), HEIGHT);
            assert!(this.distance <= last && this.distance >= 0.);
            last = this.distance;
        }
        assert!(!this.active());
    }

    #[test]
    fn a_fling_stretches_by_its_speed_and_comes_back() {
        let this = SharedOverscroll::default();
        let push = Push { fling: Some(4000.), ..finger(false) };
        Overscroll::scroll(&this, push, Pixels(20.), Pixels(HEIGHT), |delta| delta);
        let mut this = this.borrow_mut();
        let mut most = 0f32;
        for frame in 1..=300 {
            this.step(push.now + Duration::from_millis(7 * frame), HEIGHT);
            most = most.max(this.distance);
        }
        assert!(most > 0.1 && most <= 1., "{most}");
        assert!(!this.active());
    }

    #[test]
    fn the_curve_holds_the_edge_and_keeps_the_order() {
        for sign in [1., -1.] {
            let this = SharedOverscroll::default();
            Overscroll::scroll(&this, finger(false), Pixels(sign * HEIGHT), Pixels(HEIGHT), |delta| delta);
            let stretch = view(&this);
            let (near, far) = if sign > 0. { (100., 2100.) } else { (2100., 100.) };
            assert!((stretch.y(near) - near).abs() < 0.01);
            // All of it: 3.2% of the height.
            let moved = (stretch.y(far) - far) * sign;
            assert!((55. ..70.).contains(&moved), "{moved}");
            let mut last = f32::MIN;
            for y in (-500..2700).step_by(10) {
                let y = stretch.y(y as f32);
                assert!(y > last);
                last = y;
            }
        }
    }

    #[test]
    fn the_curve_is_the_shaders_the_other_way_around() {
        let this = SharedOverscroll::default();
        Overscroll::scroll(&this, finger(false), Pixels(800.), Pixels(HEIGHT), |delta| delta);
        let stretch = view(&this);
        let strength = stretch.intensity;
        for shown in [0.05f32, 0.3, 0.6, 0.95] {
            // `computeOverscrollStart`, in heights.
            let offset = 1. - shown;
            let content =
                1. / (1. + strength) - offset / (1. + strength * (0.3 + INTERPOLATION * offset));
            assert!((stretch.from_edge(content) - shown).abs() < 1e-4);
        }
    }

    #[test]
    fn the_views_own_clip_stays() {
        let this = SharedOverscroll::default();
        Overscroll::scroll(&this, finger(false), Pixels(800.), Pixels(HEIGHT), |delta| delta);
        let stretch = view(&this);
        let mut mask = ContentMask { bounds: stretch.clip };
        stretch.mask(&mut mask);
        assert_eq!(mask.bounds, stretch.clip);
    }
}
