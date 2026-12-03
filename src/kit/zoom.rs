//! ⌘+ / ⌘− / ⌘0: the menu bar panel and the app window at 100, 110 or
//! 120 %. Only those two windows zoom (the capture overlays, pins and the
//! notch island keep their size), and each keeps its size in points: the
//! window grows with its text, so the layout stays the one we draw at 100 %.
//! The largest step is the one at which the app window still fits the screen.

use egui::{Context, Key, KeyboardShortcut, Modifiers, Vec2, ViewportId};
use std::sync::atomic::{AtomicU32, Ordering};

/// The zoom steps, smallest first.
pub const STEPS: [f32; 3] = [1.0, 1.1, 1.2];

/// Where the chosen step is saved (eframe storage).
pub const STORAGE_KEY: &str = "ui_zoom";

/// The app window's viewport (drawn by the shell).
pub fn app_id() -> ViewportId {
    ViewportId::from_hash_of("cmdmeow-app")
}

/// The step the user picked (saved), as f32 bits.
static CHOSEN: AtomicU32 = AtomicU32::new(0x3f80_0000);
/// The zoom the windows have now (what native code converts with).
static APPLIED: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The step the user picked.
pub fn chosen() -> f32 {
    f32::from_bits(CHOSEN.load(Ordering::Relaxed))
}

/// Pick `z` (snapped to a step).
pub fn choose(z: f32) {
    CHOSEN.store(snap(z).to_bits(), Ordering::Relaxed);
}

/// The zoom the windows have now.
pub fn applied() -> f32 {
    f32::from_bits(APPLIED.load(Ordering::Relaxed))
}

pub fn set_applied(z: f32) {
    APPLIED.store(z.to_bits(), Ordering::Relaxed);
}

/// Viewport `id`'s zoom now: native points per egui point (1 for the
/// windows that don't zoom, and for one not zoomed yet).
pub fn of(id: ViewportId) -> f32 {
    if zooms(id) { eframe::viewport_zoom(id) } else { 1.0 }
}

/// The windows that zoom: the panel (root, also setup) and the app window.
pub fn zooms(id: ViewportId) -> bool {
    id == ViewportId::ROOT || id == app_id()
}

/// The size of this window's display in native points (`monitor_size` is in
/// the window's own points, fewer in a zoomed one): for placing windows
/// that don't zoom from a pass of one that does.
pub fn native_screen(ctx: &Context) -> Option<Vec2> {
    ctx.input(|i| i.viewport().monitor_size).filter(|s| s.x > 100.0).map(|s| s * of(ctx.viewport_id()))
}

/// The nearest step to `z`.
pub fn snap(z: f32) -> f32 {
    STEPS.iter().copied().min_by(|a, b| (a - z).abs().total_cmp(&(b - z).abs())).unwrap_or(1.0)
}

/// A zoom key in this window's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    In,
    Out,
    Reset,
}

const ZOOM_IN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus);
const ZOOM_IN_EQUALS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Equals);
const ZOOM_OUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Minus);
const ZOOM_RESET: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num0);

/// Take ⌘+ (⌘=), ⌘− or ⌘0 from this window's input.
pub fn take_keys(ctx: &Context) -> Option<Ask> {
    ctx.input_mut(|i| {
        if i.consume_shortcut(&ZOOM_RESET) {
            Some(Ask::Reset)
        } else if i.consume_shortcut(&ZOOM_IN) || i.consume_shortcut(&ZOOM_IN_EQUALS) {
            Some(Ask::In)
        } else if i.consume_shortcut(&ZOOM_OUT) {
            Some(Ask::Out)
        } else {
            None
        }
    })
}

/// The step after `z` for `ask`, at most `max`.
pub fn next(z: f32, ask: Ask, max: f32) -> f32 {
    let i = STEPS.iter().position(|s| *s == snap(z)).unwrap_or(0);
    let to = match ask {
        Ask::Reset => 0,
        Ask::In => (i + 1).min(STEPS.len() - 1),
        Ask::Out => i.saturating_sub(1),
    };
    STEPS[to].min(max.max(1.0))
}

/// Room the screen must have around the app window (menu bar, Dock).
const SCREEN_MARGIN: Vec2 = Vec2::new(0.0, 80.0);

/// The largest step at which a window of `need` points fits a screen of
/// `screen` native points (the app window at its narrowest).
pub fn max_fitting(need: Vec2, screen: Vec2) -> f32 {
    let room = screen - SCREEN_MARGIN;
    STEPS.iter().copied().filter(|z| need.x * z <= room.x && need.y * z <= room.y).fold(1.0, f32::max)
}

/// Load the saved step (screenshots and demo views stay at 100 %).
pub fn load(storage: Option<&dyn eframe::Storage>) {
    choose(storage.and_then(|s| eframe::get_value::<f32>(s, STORAGE_KEY)).unwrap_or(1.0));
}

pub fn save(storage: &mut dyn eframe::Storage) {
    eframe::set_value(storage, STORAGE_KEY, &chosen());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_up_and_down_and_stop_at_the_ends() {
        assert_eq!(next(1.0, Ask::In, 1.2), 1.1);
        assert_eq!(next(1.1, Ask::In, 1.2), 1.2);
        assert_eq!(next(1.2, Ask::In, 1.2), 1.2);
        assert_eq!(next(1.2, Ask::Out, 1.2), 1.1);
        assert_eq!(next(1.0, Ask::Out, 1.2), 1.0);
        assert_eq!(next(1.2, Ask::Reset, 1.2), 1.0);
    }

    #[test]
    fn a_small_screen_caps_the_zoom() {
        assert_eq!(next(1.1, Ask::In, 1.1), 1.1);
        let app = Vec2::new(1180.0, 640.0);
        // 14" MacBook Pro default (1512 × 982): every step fits
        assert_eq!(max_fitting(app, Vec2::new(1512.0, 982.0)), 1.2);
        // 1280 × 800: only 100 %
        assert_eq!(max_fitting(app, Vec2::new(1280.0, 800.0)), 1.0);
        // 1440 × 900: 120 % needs 1416 × 768, plus room for the menu bar and Dock
        assert_eq!(max_fitting(app, Vec2::new(1440.0, 900.0)), 1.2);
    }

    #[test]
    fn a_saved_odd_value_snaps_to_a_step() {
        assert_eq!(snap(1.13), 1.1);
        assert_eq!(snap(3.0), 1.2);
        assert_eq!(snap(0.5), 1.0);
    }
}
