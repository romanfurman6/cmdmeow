//! The notch island (Settings › General "Where CmdMeow lives": Notch).
//! It takes the menu bar panel's place: the title, Quit and Open sit either
//! side of the notch, the widgets under it. Closed, a window the size of the notch sits over it and draws
//! nothing. The pointer resting on it for a moment opens a black island
//! under the notch with the panel's widgets, the same ones, sizes and cards
//! as the menu bar panel; only the background is black, so the island and
//! the notch read as one. The pointer leaving it, Esc, or a widget's action
//! closes it. On a Mac without a notch a thin strip at the top centre of the
//! main display does the same.
//!
//! Nothing here repaints while the island is closed: the window's tracking
//! area wakes the app when the pointer comes in.

use super::panel;
use super::shell::App;
use super::tool::Cx;
use crate::kit::glass::{self, Theme};
use crate::kit::mechanics as m;
use egui::{Color32, Pos2, Rect, Shape, Vec2, ViewportBuilder, ViewportId};
use std::cell::RefCell;
use std::time::{Duration, Instant};

/// "plain-": no system blur behind it (native::apply_glass), the island
/// is only what the mask lets through.
pub const TITLE: &str = "plain-notch-island";
/// How long the pointer rests on the notch before the island opens.
const OPEN_AFTER: Duration = Duration::from_millis(150);
/// How long the pointer can be off the island before it closes.
const CLOSE_AFTER: Duration = Duration::from_millis(300);
/// Bottom corner radius of the open island.
const R_OPEN: f32 = 26.0;
/// The concave corners that join the island to the menu bar.
const EAR: f32 = 10.0;
/// Width of the hot strip on a display without a notch, and its height.
const STRIP: Vec2 = Vec2::new(200.0, 3.0);

/// Where the notch is, top-left origin, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    /// The notch, or the hot strip at the top centre when there is none.
    pub notch: Rect,
    /// The whole display it is on.
    pub screen: Rect,
    pub real: bool,
}

#[derive(Default)]
struct State {
    /// The pointer came onto the notch at.
    rest: Option<Instant>,
    /// The pointer left the open island at.
    left: Option<Instant>,
    open: bool,
    /// The window is set up (level, Spaces, tracking area).
    ready: bool,
    /// Esc was down on the last look.
    esc: bool,
    /// Closed by Esc with the pointer still on the notch: hover waits
    /// until it leaves, or it would open right back.
    hold: bool,
    /// The window is big and its mask grown (Core Animation did it).
    shown: bool,
    /// The mask shrinks back into the notch since; the window stays big
    /// until it's done.
    closing: Option<Instant>,
    /// The window size the mask was made for.
    win: Vec2,
    /// Closed on purpose (Esc, a widget's action): the pointer passing
    /// over the folding island doesn't open it again.
    shut: bool,
}

/// How long the island takes to fold back into the notch.
const CLOSE_ANIM: Duration = Duration::from_millis(220);

/// The island's outline in window points (top-left origin): the body
/// `w` wide centred in a `win_w` window, `h` tall, bottom corners `r`,
/// and the two concave ears `e` wide where it meets the menu bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    pub left: f32,
    pub right: f32,
    pub h: f32,
    pub r: f32,
    pub e: f32,
}

impl Outline {
    /// The open island filling the window.
    pub fn open(win: Vec2) -> Outline {
        Outline { left: EAR, right: win.x - EAR, h: win.y, r: R_OPEN, e: EAR }
    }
    /// The notch itself (or the strip), centred in the window.
    pub fn closed(win: Vec2, notch: Vec2, real: bool) -> Outline {
        let x = win.x / 2.0;
        Outline { left: x - notch.x / 2.0, right: x + notch.x / 2.0, h: notch.y, r: if real { 10.0 } else { notch.y / 2.0 }, e: 0.0 }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// The island is open (its widgets are on screen: live numbers keep moving).
pub fn is_open() -> bool {
    STATE.with(|s| s.borrow().open)
}

/// The top band of the open island: as tall as the notch, and room for
/// the header's buttons where there is no notch.
pub fn band(notch_h: f32) -> f32 {
    notch_h.max(40.0)
}

/// The island's width: the panel's, or wider when the header's title
/// (`title_w`) wouldn't fit whole left of the notch (`notch_w`; 0 without
/// one, where the title gets the left half).
pub fn body_width(notch_w: f32, title_w: f32) -> f32 {
    let side = 16.0 + title_w + 10.0;
    m::PANEL_WIDTH.max(notch_w + 2.0 * side).min(m::PANEL_WIDTH + 240.0).ceil()
}

/// The island's size when open (`body_w` wide, plus the ears): the header
/// band, then the panel's grid.
pub fn open_size(notch_h: f32, body_w: f32, content_h: f32, max_h: f32) -> Vec2 {
    let top = band(notch_h);
    let h = top + panel::GAP + content_h + panel::PAD;
    Vec2::new(body_w + 2.0 * EAR, h.min(max_h).max(top + 40.0))
}

/// The window's rect: closed it covers only the notch (or the strip);
/// open, the island plus the ears, centred on the notch.
pub fn window_rect(g: &Geo, open: bool, body_w: f32, content_h: f32) -> Rect {
    if !open {
        return g.notch;
    }
    let size = open_size(g.notch.height(), body_w, content_h, g.screen.height() * 0.8);
    let x = (g.notch.center().x - size.x / 2.0).clamp(g.screen.left(), g.screen.right() - size.x);
    Rect::from_min_size(Pos2::new(x, g.screen.top()), size)
}

/// Draw (or close) the island. Called every pass from the shell.
pub fn ui(app: &mut App, ctx: &egui::Context, cx: &mut Cx) {
    let want = super::place::get().notch() && app.setup.is_none() && super::onboard::is_done() && !app.demo;
    if !want {
        STATE.with(|s| *s.borrow_mut() = State::default());
        return;
    }
    let Some(g) = mac::geometry() else { return };
    let now = Instant::now();
    let content_h = panel::place(app, panel::inner_width()).1.max(40.0);
    let body_w = body_width(if g.real { g.notch.width() } else { 0.0 }, panel::title_width(app, ctx));
    let open = STATE.with(|s| s.borrow().open);
    let rect = window_rect(&g, open, body_w, content_h);
    mac::set_open(open);
    // Esc closes it even when another app has the keys (opened by hover,
    // the island never takes them)
    let esc = mac::esc_down();
    // a tap shorter than one look is still caught by the key monitor
    let esc_hit = (esc && !STATE.with(|s| s.borrow().esc)) | mac::take_esc();
    STATE.with(|s| s.borrow_mut().esc = esc);
    // the pointer, from macOS: the window gets no moves while another app is in front
    let mouse = mac::mouse();
    let over_notch = mouse.is_some_and(|p| g.notch.expand2(Vec2::new(0.0, 1.0)).contains(p));
    let over_island = mouse.is_some_and(|p| rect.contains(p));
    // during the fold the window is still the open island's
    let over_full = mouse.is_some_and(|p| window_rect(&g, true, body_w, content_h).contains(p));
    let mut changed = false;
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.hold && !over_notch {
            s.hold = false;
        }
        if !s.open && s.closing.is_some() && (over_notch || over_full) && !s.hold && !s.shut {
            // back in while it folds: it opens right back from where it is
            s.open = true;
            s.left = None;
            s.rest = None;
            changed = true;
        } else if !s.open {
            if over_notch && !s.hold {
                let t = *s.rest.get_or_insert(now);
                if now - t >= OPEN_AFTER {
                    s.open = true;
                    s.left = None;
                    changed = true;
                }
            } else {
                s.rest = None;
            }
        } else if over_island {
            s.left = None;
        } else {
            let t = *s.left.get_or_insert(now);
            if now - t >= CLOSE_AFTER {
                s.open = false;
                s.rest = None;
                changed = true;
            }
        }
    });
    let open = STATE.with(|s| s.borrow().open);
    let rest = STATE.with(|s| s.borrow().rest.is_some());
    // follow the pointer only while something can change
    if open || rest {
        ctx.request_repaint_after(Duration::from_millis(60));
    }
    // right after launch: come back until the window is set up, so the
    // first hover already wakes the app
    if !STATE.with(|s| s.borrow().ready) {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    if changed {
        ctx.request_repaint();
    }
    // stays big while Core Animation folds it back into the notch
    let closing = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.closing.is_some_and(|t| now - t >= CLOSE_ANIM) {
            s.closing = None;
            s.shut = false;
        }
        s.closing.is_some()
    });
    // also the pass that starts the fold (`shown` still set): the window
    // keeps its size and the island stays drawn under the shrinking mask
    let big = open || closing || STATE.with(|s| s.borrow().shown);
    let rect = window_rect(&g, big, body_w, content_h);
    let builder = ViewportBuilder::default()
        .with_title(TITLE)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_has_shadow(false)
        .with_active(false)
        .with_position(rect.min)
        .with_inner_size(rect.size());
    let id = ViewportId::from_hash_of(TITLE);
    let notch = g.notch;
    let real = g.real;
    let queued = cx.len();
    let mut close = open && esc_hit;
    let mut by_esc = close;
    crate::kit::viewport::show(ctx, id, builder, |ui, _| {
        if !STATE.with(|s| s.borrow().ready) {
            if mac::setup(id, rect) {
                mac::watch_esc(ctx);
                STATE.with(|s| s.borrow_mut().ready = true);
            }
        }
        // open and close are Core Animation on a mask over the window
        // (the window isn't resized every frame, egui draws the island once
        // at its full size)
        let (shown, was_closing) = STATE.with(|s| (s.borrow().shown, s.borrow().closing.is_some()));
        let win = rect.size();
        let small = Outline::closed(win, notch.size(), real);
        if open && !shown {
            mac::grow(id, rect, small, Outline::open(win));
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.shown = true;
                s.closing = None;
                s.win = win;
            });
            ui.ctx().request_repaint();
        } else if open && STATE.with(|s| s.borrow().win) != win {
            // more or fewer widgets: the window changed, so does the mask
            mac::refit(id, Outline::open(win));
            STATE.with(|s| s.borrow_mut().win = win);
        } else if !open && shown {
            mac::shrink(id, Outline::open(win), small, CLOSE_ANIM);
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.shown = false;
                s.closing = Some(Instant::now());
            });
            // one more pass when it's folded, to make the window small again
            // (on the app's context: a pass asked of the island alone was
            // dropped, and the window stayed big until the pointer moved)
            // from a thread: right after launch a timed repaint came ~5 s late
            let wake = ctx.clone();
            let _ = std::thread::Builder::new().name("notch-fold".into()).spawn(move || {
                std::thread::sleep(CLOSE_ANIM + Duration::from_millis(15));
                wake.request_repaint_of(ViewportId::ROOT);
                std::thread::sleep(Duration::from_millis(60));
                wake.request_repaint_of(ViewportId::ROOT);
            });
        }
        let full = ui.max_rect();
        if !big && !was_closing && full.width() <= notch.width() + 1.0 {
            // only once the window is the notch's size again: the last
            // frame of the open island is still in it until egui redraws
            mac::unmask(id);
        } else if !big && !was_closing {
            // the window is still shrinking: look again shortly
            ctx.request_repaint_after_for(Duration::from_millis(30), ViewportId::ROOT);
        }
        let p = ui.painter().clone();
        if !big {
            // closed: the notch itself; without one, a faint strip
            if !real {
                p.rect_filled(full, full.height() / 2.0, Color32::from_black_alpha(120));
            }
            return;
        }
        let body = Rect::from_min_max(Pos2::new(full.left() + EAR, full.top()), Pos2::new(full.right() - EAR, full.bottom()));
        p.rect_filled(body, egui::CornerRadius { nw: 0, ne: 0, sw: R_OPEN as u8, se: R_OPEN as u8 }, Color32::BLACK);
        ears(&p, body, EAR);
        // the widgets: the panel's, drawn on the dark palette (the island is
        // black in every theme; Miami keeps its own)
        let was = glass::theme();
        if was == Theme::Light {
            glass::set_theme(Theme::Dark);
        }
        let top = band(notch.height());
        // the panel's own grid, at its own width all the way (laid out on a
        // body still growing, cells had no room): the body only clips it
        let gw = panel::inner_width();
        let grid = Rect::from_min_max(Pos2::new(body.center().x - gw / 2.0, body.top() + top + panel::GAP), Pos2::new(body.center().x + gw / 2.0, body.bottom() - panel::PAD));
        ui.set_clip_rect(body.intersect(full));
        let (placed, need) = panel::place(app, gw);
        let mut draw = |ui: &mut egui::Ui, origin: Pos2| {
            for w in &placed {
                panel::draw_widget(app, ui, w, w.rect.translate(origin.to_vec2()), cx);
            }
        };
        if need > grid.height() + 0.5 {
            // as in the panel: the bar runs in the right padding, and the
            // cards' edges stay inside the clip
            let scroll_r = Rect::from_min_max(grid.min, Pos2::new(grid.right() + panel::PAD - 2.0, grid.bottom()));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(scroll_r).layout(egui::Layout::top_down(egui::Align::Min)));
            child.spacing_mut().scroll.floating_allocated_width = 0.0;
            child.set_clip_rect(grid.expand2(Vec2::new(panel::PAD, 8.0)).intersect(body));
            egui::ScrollArea::vertical().id_salt("notch-widgets").auto_shrink([false, false]).show(&mut child, |ui| {
                let (origin, _) = ui.allocate_exact_size(Vec2::new(grid.width(), need), egui::Sense::hover());
                draw(ui, origin.min);
            });
        } else {
            draw(ui, grid.min);
        }
        // the panel's header either side of the notch: the title on the
        // left, Quit and Open on the right
        let nl = full.center().x - notch.width() / 2.0;
        let opened_app = app.app_open;
        ui.set_clip_rect(full);
        let x0 = body.left() + 16.0;
        let title_right = if real { nl - 8.0 } else { body.center().x };
        panel::header_at(app, ui, x0, title_right, body.right() - 14.0, body.top() + top / 2.0);
        if app.app_open && !opened_app {
            close = true;
        }
        if was == Theme::Light {
            glass::set_theme(was);
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
            by_esc = true;
        }
    });
    // a widget asked for something (a page, a capture): the island steps aside
    if close || cx.len() > queued {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.open {
                s.open = false;
                s.rest = None;
                s.left = None;
                s.hold = by_esc;
                s.shut = true;
            }
        });
        ctx.request_repaint();
    }
}


/// The two concave corners where the island meets the menu bar, `e` wide.
fn ears(p: &egui::Painter, body: Rect, e: f32) {
    if e < 0.5 {
        return;
    }
    for left in [true, false] {
        // the corner point on the menu bar, and the arc from the body's side down to it
        let (corner, side) = if left { (Pos2::new(body.left() - e, body.top()), body.left()) } else { (Pos2::new(body.right() + e, body.top()), body.right()) };
        let centre = Pos2::new(corner.x, body.top() + e);
        let mut pts = vec![Pos2::new(side, body.top())];
        let n = 8;
        for i in 0..=n {
            // from the side (pointing at the body) round to the top
            let a = std::f32::consts::FRAC_PI_2 * i as f32 / n as f32;
            let (dx, dy) = (a.cos() * e, -a.sin() * e);
            pts.push(Pos2::new(if left { centre.x + dx } else { centre.x - dx }, centre.y + dy));
        }
        // a fan from the body's top corner fills the space outside the arc
        let mut mesh = egui::epaint::Mesh::default();
        mesh.colored_vertex(pts[0], Color32::BLACK);
        for q in &pts[1..] {
            mesh.colored_vertex(*q, Color32::BLACK);
        }
        for i in 1..pts.len() as u32 - 1 {
            mesh.add_triangle(0, i, i + 1);
        }
        p.add(Shape::mesh(mesh));
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Geo;
    use egui::{Pos2, Rect, Vec2};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, sel};
    use objc2_app_kit::{NSEvent, NSScreen, NSWindow, NSWindowCollectionBehavior};
    use objc2_foundation::{MainThreadMarker, NSEdgeInsets, NSRect};

    fn top(mtm: MainThreadMarker) -> f64 {
        NSScreen::screens(mtm).firstObject().map(|s| s.frame().size.height).unwrap_or(0.0)
    }

    fn flip(top: f64, f: NSRect) -> Rect {
        Rect::from_min_size(Pos2::new(f.origin.x as f32, (top - f.origin.y - f.size.height) as f32), Vec2::new(f.size.width as f32, f.size.height as f32))
    }

    /// The built-in display's notch; without one, a strip at the top centre
    /// of the display with the menu bar.
    pub fn geometry() -> Option<Geo> {
        let mtm = MainThreadMarker::new()?;
        let t = top(mtm);
        let screens = NSScreen::screens(mtm);
        for s in screens.iter() {
            let has: bool = unsafe { msg_send![&*s, respondsToSelector: sel!(auxiliaryTopLeftArea)] };
            if !has {
                continue;
            }
            let ins: NSEdgeInsets = unsafe { msg_send![&*s, safeAreaInsets] };
            if ins.top <= 0.0 {
                continue;
            }
            let frame = s.frame();
            let l: NSRect = unsafe { msg_send![&*s, auxiliaryTopLeftArea] };
            let r: NSRect = unsafe { msg_send![&*s, auxiliaryTopRightArea] };
            let screen = flip(t, frame);
            let x0 = screen.left() + l.size.width as f32;
            let x1 = screen.right() - r.size.width as f32;
            if x1 - x0 < 40.0 {
                continue;
            }
            let notch = Rect::from_min_max(Pos2::new(x0, screen.top()), Pos2::new(x1, screen.top() + ins.top as f32));
            return Some(Geo { notch, screen, real: true });
        }
        let s = screens.firstObject()?;
        let screen = flip(t, s.frame());
        let notch = Rect::from_center_size(Pos2::new(screen.center().x, screen.top() + super::STRIP.y / 2.0), super::STRIP);
        Some(Geo { notch, screen, real: false })
    }

    static ESC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// An Esc press seen since the last call.
    pub fn take_esc() -> bool {
        ESC.swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// Watch Esc presses for the app's life: the island never takes the
    /// keys, so a global monitor (other apps in front; needs Accessibility,
    /// as the shortcuts do) and a local one (ours in front).
    pub fn watch_esc(ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        let ctx_g = ctx.clone();
        let global = block2::RcBlock::new(move |e: std::ptr::NonNull<AnyObject>| {
            let code: u16 = unsafe { msg_send![e.as_ref(), keyCode] };
            if code == 0x35 {
                ESC.store(true, Ordering::Relaxed);
                ctx_g.request_repaint();
            }
        });
        let ctx_l = ctx.clone();
        let local = block2::RcBlock::new(move |e: std::ptr::NonNull<AnyObject>| -> *mut AnyObject {
            let code: u16 = unsafe { msg_send![e.as_ref(), keyCode] };
            if code == 0x35 {
                ESC.store(true, Ordering::Relaxed);
                ctx_l.request_repaint();
            }
            e.as_ptr()
        });
        unsafe {
            // NSEventMaskKeyDown
            let mask: u64 = 1 << 10;
            let g: Option<Retained<AnyObject>> = msg_send![class!(NSEvent), addGlobalMonitorForEventsMatchingMask: mask, handler: &*global];
            let l: Option<Retained<AnyObject>> = msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: mask, handler: &*local];
            // watched for the app's whole life
            std::mem::forget(g);
            std::mem::forget(l);
        }
        std::mem::forget(global);
        std::mem::forget(local);
        // the monitors missed the first short tap after launch (M1: a
        // 30 ms Esc was lost until a key had gone by): while the island is
        // open, also look at Esc every 8 ms off the main thread, no egui frames
        let ctx_p = ctx.clone();
        let _ = std::thread::Builder::new().name("notch-esc".into()).spawn(move || {
            let mut was = false;
            loop {
                if !OPEN.load(Ordering::Relaxed) {
                    was = false;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
                let down = esc_down();
                if down && !was {
                    ESC.store(true, Ordering::Relaxed);
                    ctx_p.request_repaint();
                }
                was = down;
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        });
    }

    /// The island is open (for the Esc watcher).
    pub static OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub fn set_open(on: bool) {
        OPEN.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    #[allow(non_snake_case)]
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPathCreateMutable() -> *mut std::ffi::c_void;
        fn CGPathMoveToPoint(p: *mut std::ffi::c_void, m: *const std::ffi::c_void, x: f64, y: f64);
        fn CGPathAddLineToPoint(p: *mut std::ffi::c_void, m: *const std::ffi::c_void, x: f64, y: f64);
        fn CGPathAddQuadCurveToPoint(p: *mut std::ffi::c_void, m: *const std::ffi::c_void, cx: f64, cy: f64, x: f64, y: f64);
        fn CGPathCloseSubpath(p: *mut std::ffi::c_void);
        fn CGPathRelease(p: *mut std::ffi::c_void);
    }

    /// A CGPath of `s` (always the same elements, so one animates into the
    /// other); `up`: the layer's y grows upwards in an `h` tall window.
    unsafe fn path(s: super::Outline, h: f32, up: bool) -> *mut std::ffi::c_void {
        let y = |v: f32| if up { (h - v) as f64 } else { v as f64 };
        let x = |v: f32| v as f64;
        let n = std::ptr::null();
        let p = CGPathCreateMutable();
        let (l, r, b, rr, e) = (s.left, s.right, s.h, s.r.min((s.right - s.left) / 2.0).min(s.h), s.e);
        CGPathMoveToPoint(p, n, x(l - e), y(0.0));
        CGPathAddQuadCurveToPoint(p, n, x(l), y(0.0), x(l), y(e));
        CGPathAddLineToPoint(p, n, x(l), y(b - rr));
        CGPathAddQuadCurveToPoint(p, n, x(l), y(b), x(l + rr), y(b));
        CGPathAddLineToPoint(p, n, x(r - rr), y(b));
        CGPathAddQuadCurveToPoint(p, n, x(r), y(b), x(r), y(b - rr));
        CGPathAddLineToPoint(p, n, x(r), y(e));
        CGPathAddQuadCurveToPoint(p, n, x(r), y(0.0), x(r + e), y(0.0));
        CGPathCloseSubpath(p);
        p
    }

    /// The viewport's root layer and window.
    fn layer(id: egui::ViewportId) -> Option<(Retained<AnyObject>, Retained<NSWindow>)> {
        let view = eframe::viewport_ns_view(id)?;
        let view = unsafe { (view as *const AnyObject).as_ref() }?;
        unsafe {
            let _: () = msg_send![view, setWantsLayer: true];
            let root: Option<Retained<AnyObject>> = msg_send![view, layer];
            let window: Option<Retained<NSWindow>> = msg_send![view, window];
            Some((root?, window?))
        }
    }

    fn reduce_motion() -> bool {
        unsafe {
            let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
            msg_send![&*ws, accessibilityDisplayShouldReduceMotion]
        }
    }

    /// Put the mask `to` on the window and animate it there from `from`
    /// (a spring, or `dur` eased in when `spring` is false).
    /// `dur` 0 and no spring: just set it.
    fn morph(root: &AnyObject, win: Vec2, from: super::Outline, to: super::Outline, spring: bool, dur: f64) {
        use objc2_foundation::NSString;
        unsafe {
            let up: bool = {
                let flipped: bool = msg_send![root, contentsAreFlipped];
                !flipped
            };
            let a = path(from, win.y, up);
            let b = path(to, win.y, up);
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: true];
            let mask: Option<Retained<AnyObject>> = msg_send![root, mask];
            let mask = match mask {
                Some(m) => m,
                None => {
                    let m: Retained<AnyObject> = msg_send![class!(CAShapeLayer), layer];
                    let _: () = msg_send![root, setMask: &*m];
                    m
                }
            };
            // still moving (back in during the fold, more widgets mid-spring):
            // carry on from where it is on screen, not from `from`
            let island = NSString::from_str("island");
            let running: Option<Retained<AnyObject>> = msg_send![&*mask, animationForKey: &*island];
            let mut now: *const AnyObject = std::ptr::null();
            let mut pres_keep: Option<Retained<AnyObject>> = None;
            if running.is_some() {
                let pres: Option<Retained<AnyObject>> = msg_send![&*mask, presentationLayer];
                if let Some(pres) = pres {
                    let p: PathRef = msg_send![&*pres, path];
                    now = p.0 as *const AnyObject;
                    pres_keep = Some(pres);
                }
                let _: () = msg_send![&*mask, removeAnimationForKey: &*island];
            }
            let frame = NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(win.x as f64, win.y as f64));
            let _: () = msg_send![&*mask, setFrame: frame];
            let _: () = msg_send![&*mask, setPath: PathRef(b)];
            if (spring || dur > 0.0) && !reduce_motion() {
                let key = NSString::from_str("path");
                let anim: Retained<AnyObject> = if spring {
                    let s: Retained<AnyObject> = msg_send![class!(CASpringAnimation), animationWithKeyPath: &*key];
                    let _: () = msg_send![&*s, setMass: 1.0f64];
                    let _: () = msg_send![&*s, setStiffness: 280.0f64];
                    let _: () = msg_send![&*s, setDamping: 24.0f64];
                    let settle: f64 = msg_send![&*s, settlingDuration];
                    let _: () = msg_send![&*s, setDuration: settle];
                    s
                } else {
                    let s: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*key];
                    let _: () = msg_send![&*s, setDuration: dur];
                    let ease: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*NSString::from_str("easeIn")];
                    let _: () = msg_send![&*s, setTimingFunction: &*ease];
                    s
                };
                let _: () = msg_send![&*anim, setFromValue: if now.is_null() { a as *const AnyObject } else { now }];
                let _: () = msg_send![&*anim, setToValue: b as *const AnyObject];
                let _: () = msg_send![&*mask, addAnimation: &*anim, forKey: &*island];
            }
            // the new path and its animation land in the same frame (a
            // frame of the bare end shape blinked otherwise)
            let _: () = msg_send![class!(CATransaction), commit];
            drop(pres_keep);
            CGPathRelease(a);
            CGPathRelease(b);
        }
    }

    #[link(name = "QuartzCore", kind = "framework")]
    extern "C" {
        fn CACurrentMediaTime() -> f64;
    }

    /// Widgets fade in after the shape starts to open.
    const FADE_IN_AFTER: f64 = 0.06;
    const FADE_IN: f64 = 0.18;
    /// And out before it folds.
    const FADE_OUT: f64 = 0.08;

    /// A black layer over the whole island, above what egui draws: its
    /// opacity going 1 → 0 fades the widgets in on black with no egui frames.
    /// `shown`: the widgets show (veil off). Carries on from where it is on
    /// screen if it is still fading.
    fn veil(root: &AnyObject, win: Vec2, shown: bool) {
        use objc2_foundation::NSString;
        unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: true];
            let name = NSString::from_str("cmdmeow-veil");
            let subs: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = msg_send![root, sublayers];
            let found = subs.and_then(|a| a.iter().find(|l| {
                let n: Option<Retained<NSString>> = msg_send![&**l, name];
                n.is_some_and(|n| n.to_string() == "cmdmeow-veil")
            }));
            let layer = match found {
                Some(l) => l,
                None => {
                    let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
                    let _: () = msg_send![&*l, setName: &*name];
                    let black: Retained<AnyObject> = msg_send![class!(NSColor), blackColor];
                    let cg: ColorRef = msg_send![&*black, CGColor];
                    let _: () = msg_send![&*l, setBackgroundColor: cg];
                    let _: () = msg_send![&*l, setOpacity: 0.0f32];
                    let _: () = msg_send![root, addSublayer: &*l];
                    l
                }
            };
            let frame = NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(win.x as f64, win.y as f64));
            let _: () = msg_send![&*layer, setFrame: frame];
            let fade = NSString::from_str("fade");
            let running: Option<Retained<AnyObject>> = msg_send![&*layer, animationForKey: &*fade];
            let mut from: f32 = if shown { 1.0 } else { 0.0 };
            if running.is_some() {
                let pres: Option<Retained<AnyObject>> = msg_send![&*layer, presentationLayer];
                if let Some(pres) = pres {
                    from = msg_send![&*pres, opacity];
                }
                let _: () = msg_send![&*layer, removeAnimationForKey: &*fade];
            }
            let to: f32 = if shown { 0.0 } else { 1.0 };
            let _: () = msg_send![&*layer, setOpacity: to];
            if !reduce_motion() && from != to {
                let key = NSString::from_str("opacity");
                let a: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*key];
                let _: () = msg_send![&*a, setFromValue: &*objc2_foundation::NSNumber::new_f32(from)];
                let _: () = msg_send![&*a, setToValue: &*objc2_foundation::NSNumber::new_f32(to)];
                let (delay, dur, curve) = if shown { (if running.is_some() { 0.0 } else { FADE_IN_AFTER }, FADE_IN, "easeOut") } else { (0.0, FADE_OUT, "easeIn") };
                let _: () = msg_send![&*a, setDuration: dur];
                if delay > 0.0 {
                    let _: () = msg_send![&*a, setBeginTime: CACurrentMediaTime() + delay];
                    // hold the veil on until the fade starts
                    let back = NSString::from_str("backwards");
                    let _: () = msg_send![&*a, setFillMode: &*back];
                }
                let ease: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*NSString::from_str(curve)];
                let _: () = msg_send![&*a, setTimingFunction: &*ease];
                let _: () = msg_send![&*layer, addAnimation: &*a, forKey: &*fade];
            }
            let _: () = msg_send![class!(CATransaction), commit];
        }
    }

    /// CGColorRef, for `setBackgroundColor:`.
    #[repr(transparent)]
    struct ColorRef(*const std::ffi::c_void);
    unsafe impl objc2::Encode for ColorRef {
        const ENCODING: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGColor", &[]));
    }

    /// Open: the window jumps to its full size at once, and the mask grows
    /// from the notch with a spring.
    pub fn grow(id: egui::ViewportId, at: Rect, from: super::Outline, to: super::Outline) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some((root, window)) = layer(id) else { return };
        let frame = NSRect::new(
            objc2_foundation::NSPoint::new(at.left() as f64, top(mtm) - at.bottom() as f64),
            objc2_foundation::NSSize::new(at.width() as f64, at.height() as f64),
        );
        let _: () = unsafe { msg_send![&*window, setIgnoresMouseEvents: false] };
        window.setFrame_display(frame, true);
        morph(&root, at.size(), from, to, true, 0.0);
        veil(&root, at.size(), true);
    }

    /// Close: the mask folds back into the notch in `dur`; the window
    /// goes small after.
    pub fn shrink(id: egui::ViewportId, from: super::Outline, to: super::Outline, dur: std::time::Duration) {
        let Some((root, window)) = layer(id) else { return };
        // clicks go through at once: the window stays big (masked) until
        // egui makes it small, and must not take them meanwhile
        let _: () = unsafe { msg_send![&*window, setIgnoresMouseEvents: true] };
        let win = Vec2::new(from.right + from.e, from.h);
        morph(&root, win, from, to, false, dur.as_secs_f64());
        veil(&root, win, false);
    }

    /// The open island in a window that changed size: the mask follows.
    pub fn refit(id: egui::ViewportId, to: super::Outline) {
        let Some((root, _)) = layer(id) else { return };
        let win = Vec2::new(to.right + to.e, to.h);
        morph(&root, win, to, to, false, 0.0);
        veil(&root, win, true);
    }

    /// CGPathRef, for `setPath:` and `path`.
    #[repr(transparent)]
    struct PathRef(*mut std::ffi::c_void);
    unsafe impl objc2::Encode for PathRef {
        const ENCODING: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGPath", &[]));
    }

    /// Closed: no mask (the window is the notch's size).
    pub fn unmask(id: egui::ViewportId) {
        let Some((root, window)) = layer(id) else { return };
        // notch-sized again: hover on it wakes the app
        let _: () = unsafe { msg_send![&*window, setIgnoresMouseEvents: false] };
        unsafe {
            let mask: Option<Retained<AnyObject>> = msg_send![&*root, mask];
            if mask.is_some() {
                let _: () = msg_send![class!(CATransaction), begin];
                let _: () = msg_send![class!(CATransaction), setDisableActions: true];
                let _: () = msg_send![&*root, setMask: std::ptr::null::<AnyObject>()];
                let subs: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = msg_send![&*root, sublayers];
                for l in subs.iter().flat_map(|a| a.iter()) {
                    let n: Option<Retained<objc2_foundation::NSString>> = msg_send![&*l, name];
                    if n.is_some_and(|n| n.to_string() == "cmdmeow-veil") {
                        let _: () = msg_send![&*l, removeAllAnimations];
                        let _: () = msg_send![&*l, setOpacity: 0.0f32];
                    }
                }
                let _: () = msg_send![class!(CATransaction), commit];
            }
        }
    }

    /// Esc is held, wherever the keys go (no permission needed to read it).
    pub fn esc_down() -> bool {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
        }
        // kCGEventSourceStateCombinedSessionState, kVK_Escape
        unsafe { CGEventSourceKeyState(0, 0x35) }
    }

    /// The pointer, top-left origin.
    pub fn mouse() -> Option<Pos2> {
        let mtm = MainThreadMarker::new()?;
        let p = NSEvent::mouseLocation();
        Some(Pos2::new(p.x as f32, (top(mtm) - p.y) as f32))
    }

    /// Above the menu bar, on every Space and over full-screen apps, and a
    /// tracking area that wakes the app when the pointer comes in even while
    /// another app is in front. True once done.
    pub fn setup(id: egui::ViewportId, at: Rect) -> bool {
        let Some(mtm) = MainThreadMarker::new() else { return false };
        let Some(view) = eframe::viewport_ns_view(id) else { return false };
        let Some(view) = (unsafe { (view as *const AnyObject).as_ref() }) else { return false };
        let window: Option<Retained<NSWindow>> = unsafe { msg_send![view, window] };
        let Some(window) = window else { return false };
        // NSMainMenuWindowLevel + 3: over the menu bar, as the notch is
        window.setLevel(27);
        window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle);
        window.setHasShadow(false);
        // made before its level was raised, macOS kept it under the menu
        // bar: put it on the notch now (the builder won't ask again)
        let frame = NSRect::new(
            objc2_foundation::NSPoint::new(at.left() as f64, top(mtm) - at.bottom() as f64),
            objc2_foundation::NSSize::new(at.width() as f64, at.height() as f64),
        );
        window.setFrame_display(frame, true);
        unsafe {
            // NSTrackingMouseEnteredAndExited | MouseMoved | ActiveAlways | InVisibleRect
            let opts: usize = 0x01 | 0x02 | 0x80 | 0x200;
            let bounds: NSRect = msg_send![view, bounds];
            let area: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSTrackingArea), alloc];
            let area: Option<Retained<AnyObject>> = msg_send![area, initWithRect: bounds, options: opts, owner: view, userInfo: std::ptr::null_mut::<AnyObject>()];
            if let Some(area) = area {
                let _: () = msg_send![view, addTrackingArea: &*area];
            }
        }
        true
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    use super::Geo;
    pub fn geometry() -> Option<Geo> {
        None
    }
    pub fn mouse() -> Option<egui::Pos2> {
        None
    }
    pub fn esc_down() -> bool {
        false
    }
    pub fn grow(_id: egui::ViewportId, _at: egui::Rect, _from: super::Outline, _to: super::Outline) {}
    pub fn shrink(_id: egui::ViewportId, _from: super::Outline, _to: super::Outline, _dur: std::time::Duration) {}
    pub fn unmask(_id: egui::ViewportId) {}
    pub fn refit(_id: egui::ViewportId, _to: super::Outline) {}
    pub fn take_esc() -> bool {
        false
    }
    pub fn watch_esc(_ctx: &egui::Context) {}
    pub fn set_open(_on: bool) {}
    pub fn setup(_id: egui::ViewportId, _at: egui::Rect) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo() -> Geo {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1512.0, 982.0));
        Geo { notch: Rect::from_min_max(Pos2::new(662.0, 0.0), Pos2::new(850.0, 32.0)), screen, real: true }
    }

    #[test]
    fn closed_covers_only_the_notch() {
        let g = geo();
        assert_eq!(window_rect(&g, false, 380.0, 300.0), g.notch);
    }

    #[test]
    fn open_is_the_panel_grid_centred_under_the_notch() {
        let g = geo();
        let r = window_rect(&g, true, m::PANEL_WIDTH, 200.0);
        assert_eq!(r.top(), 0.0);
        assert!((r.center().x - g.notch.center().x).abs() < 0.01);
        assert_eq!(r.width(), m::PANEL_WIDTH + 2.0 * EAR);
        assert_eq!(r.height(), band(32.0) + panel::GAP + 200.0 + panel::PAD);
        // never taller than most of the display
        assert!(window_rect(&g, true, m::PANEL_WIDTH, 5000.0).height() <= g.screen.height() * 0.8 + 0.01);
    }

    #[test]
    fn a_long_title_widens_the_island_so_it_fits_left_of_the_notch() {
        // a short one keeps the panel's width
        assert_eq!(body_width(188.0, 40.0), m::PANEL_WIDTH.ceil());
        let w = body_width(188.0, 150.0);
        assert!((w - 188.0) / 2.0 >= 16.0 + 150.0 + 10.0 - 0.01);
        // never wider than the cap
        assert_eq!(body_width(188.0, 2000.0), (m::PANEL_WIDTH + 240.0).ceil());
    }

    #[test]
    fn the_island_window_gets_no_system_blur() {
        assert!(TITLE.starts_with(crate::kit::native::PLAIN_WINDOW));
    }

    #[test]
    fn the_closed_shape_is_the_notch_in_the_middle_of_the_window() {
        let win = Vec2::new(400.0, 600.0);
        let c = Outline::closed(win, Vec2::new(188.0, 32.0), true);
        assert_eq!((c.left, c.right, c.h, c.e), (106.0, 294.0, 32.0, 0.0));
        let o = Outline::open(win);
        assert_eq!((o.left, o.right, o.h), (EAR, 400.0 - EAR, 600.0));
    }
}
