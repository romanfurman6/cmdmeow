//! The app shell: a menu-bar icon that drops down the widget panel, and a full window with a page per tool. It knows
//! tools only through the [`Tool`] trait.

use super::settings::{widget_key, Avail, Entry, WidgetPrefs};
use super::tool::{Action, Cx, Size, Tool, ToolEnv, View, WidgetSpec};
use crate::kit::glass::{self, *};
use crate::kit::mechanics as m;
use egui::{Color32, Pos2, Rect, Vec2, ViewportCommand};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

/// How often the app wakes while nothing is on screen.
const HIDDEN_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long opening the app window keeps pulling it to the front, and the
/// longest the menu panel waits for it before stepping aside anyway.
/// How long after a press on the menu bar icon a press "elsewhere" is taken
/// as that same press.
const ICON_PRESS_ECHO: std::time::Duration = std::time::Duration::from_millis(300);
const APP_FOCUS_GRACE: std::time::Duration = std::time::Duration::from_millis(700);

/// When the open cover (M5) can go: the window's frames have been coming
/// steadily for a while. A paint that holds the main thread (the ~1 s
/// nextDrawable wait behind the grey window) shows as a long gap between
/// passes; the cover stays until passes have run without one for `CALM`.
struct OpenCover {
    made: Instant,
    last: Instant,
    calm_since: Instant,
}

impl OpenCover {
    /// How often the window draws while the cover is up.
    const TICK: std::time::Duration = std::time::Duration::from_millis(50);
    /// A gap between passes this long means a paint held the main thread.
    const STALL: std::time::Duration = std::time::Duration::from_millis(250);
    const CALM: std::time::Duration = std::time::Duration::from_millis(300);
    const LEAST: std::time::Duration = std::time::Duration::from_millis(600);
    const MOST: std::time::Duration = std::time::Duration::from_secs(4);

    fn new() -> Self {
        let now = Instant::now();
        OpenCover { made: now, last: now, calm_since: now }
    }

    /// Note a pass at `now`; true when the cover can go.
    fn done(&mut self, now: Instant) -> bool {
        if now.duration_since(self.last) >= Self::STALL {
            self.calm_since = now;
        }
        self.last = now;
        let age = now.duration_since(self.made);
        age >= Self::MOST || (age >= Self::LEAST && now.duration_since(self.calm_since) >= Self::CALM)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Panel,
    Window,
    /// First-run setup drawn in the root window (screenshots only; the real
    /// app shows setup in its own window).
    Setup,
    /// The System Settings helper card alone (screenshots only).
    FdaHelp,
}

pub struct Options {
    pub screenshot: Option<PathBuf>,
    pub view: String,
}

pub struct App {
    pub tools: Vec<Box<dyn Tool>>,
    pub mode: Mode,
    /// Tool whose page the full window shows.
    pub page: usize,
    pub demo: bool,
    /// The panel's widgets in order, with on/off.
    pub widgets: Vec<Entry>,
    /// Ids of the tools the user turned off: their widgets, pages, menu
    /// entries and suggestions are hidden.
    pub tools_off: Vec<String>,
    /// The window shows Settings (the widget editor) instead of a tool page.
    pub settings_open: bool,
    /// Settings tab: 0 widgets, 1 tools.
    pub settings_tab: usize,
    /// A widget being dragged in the editor.
    pub drag: Option<super::editor::Drag>,
    /// The widget selected in Settings › Widgets (its size bar shows).
    pub edit_sel: Option<String>,
    /// The search text above the widget gallery in Settings › Widgets.
    pub widget_search: String,
    /// The widget whose sizes the gallery shows.
    pub gallery_pick: Option<String>,
    // window/tray state
    tray: Option<tray_icon::TrayIcon>,
    tray_rx: Receiver<tray_icon::TrayIconEvent>,
    /// Presses on the menu bar icon, from the app's own event watch (see
    /// `native::watch_menu_icon_presses`); when that watch runs, tray-icon's
    /// clicks are not used.
    icon_rx: Option<Receiver<()>>,
    /// Presses that went to other apps (`native::watch_clicks_elsewhere`).
    elsewhere_rx: Receiver<()>,
    /// The menu bar icon shows pressed (the panel is open).
    icon_lit: bool,
    tray_title: String,
    /// Whether the menu bar icon is shown (see `update_tray_title`).
    tray_shown: Option<bool>,
    anchor: Option<Pos2>,
    /// The usable part of the menu bar icon's display (below the menu bar),
    /// from the icon itself: the panel stays inside it.
    menu_screen: Option<Rect>,
    visible: bool,
    had_focus: bool,
    /// The panel opened from a press on the icon: take the keyboard (and
    /// make the app active) until then. macOS turns activation down while
    /// the press is still on the menu bar, so it's asked again each pass.
    want_focus: Option<Instant>,
    /// The last press on the menu bar icon: the same press can also reach
    /// the click-elsewhere watch (macOS 26), which hid the panel it opened.
    icon_pressed: Option<Instant>,
    last_hide: Instant,
    /// When a click on the icon last stopped a recording: the same click's
    /// release (or a quick second click) doesn't open the panel.
    tray_stopped: Option<Instant>,
    pub app_open: bool,
    /// When the window was asked for (dev log: how long the first frame took).
    pub app_asked: Option<Instant>,
    /// The open cover (M5) under the app window's first frames, while it's up.
    open_cover: Option<OpenCover>,
    /// When the app window (or setup in it) last drew.
    app_drawn: Option<Instant>,
    /// When the system appearance (and new windows' glass) was last checked.
    theme_checked: Option<Instant>,
    app_focus: bool,
    /// Until then, keep bringing the app window forward while it isn't key:
    /// on its first frames macOS can still hand focus back to the app that
    /// was in front before the menu bar click.
    app_focus_until: Option<Instant>,
    /// The app window closed: when its Dock icon goes.
    dock_off_at: Option<Instant>,
    /// The panel waits for the app window to take focus before it hides;
    /// hiding it first left the app with no window, so macOS activated the
    /// previous app and the new window opened behind it.
    panel_hide_after_open: Option<Instant>,
    pending_shape: bool,
    /// The zoom changed last pass: place the panel again this pass, once
    /// its input is in the new points.
    zoom_reshape: bool,
    /// ⌘+ / ⌘− / ⌘0 pressed in the app window, for the next pass.
    zoom_ask: Option<crate::kit::zoom::Ask>,
    /// The theme the panel was last painted in. A hidden window keeps its
    /// last frame, so after a theme switch it is painted once while still
    /// hidden; otherwise opening it showed the old theme for a frame.
    panel_theme: Option<glass::Theme>,
    /// A hidden paint of the panel was asked for: the next pass paints.
    panel_paint_asked: bool,
    screenshot: Option<PathBuf>,
    frame: u64,
    /// last (ppp, native ppp) logged under CMDMEOW_SCALE_LOG
    debug_scale: Option<(f32, Option<f32>)>,
    pub toast: Option<(String, Instant)>,
    /// The button on the toast (P11), when it has one.
    pub toast_fix: Option<crate::kit::toast::Fix>,
    /// First-run setup, while its window is open.
    pub setup: Option<super::onboard::Setup>,
    /// Live permission statuses (setup and Settings › General).
    pub perm_watch: super::onboard::PermWatch,
    /// Keep the panel hidden at launch (setup opens instead).
    start_hidden: bool,
    /// Right after setup hands over to the panel: macOS moves focus around
    /// while the setup window closes and the Dock icon goes; the panel must
    /// not take that for a click elsewhere.
    hold_panel: Option<Instant>,
    /// `cmdmeow://open/<tool>[/<route>]` links, as (tool, route).
    links: Option<crate::kit::url_scheme::Inbox<(String, String)>>,
    /// The update notice was shown last frame (see `kit::update`).
    update_banner: bool,
    /// The cat's tidy shortcut, and whether it is bound.
    cat_keys: Option<crate::kit::hotkeys::Keys<bool>>,
    cat_bound: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        install_fonts(&cc.egui_ctx);
        // no egui zoom: ⌘+ / ⌘− scaled the UI but not the windows (the app
        // window kept its pixel size, so the layout got fewer points than
        // its minimum and overlapped) nor the Core Animation layers, the
        // capture overlays and the notch, which work in native points. The
        // zoom was also saved with egui's memory, so one ⌘+ stayed broken
        // after a relaunch: reset it here for anyone who already pressed it.
        // ⌘+ / ⌘− zoom the panel and the app window instead (kit::zoom,
        // follow_zoom). The capture editor keeps them for its picture zoom.
        cc.egui_ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            o.zoom_factor = 1.0;
        });
        if opts.screenshot.is_none() {
            crate::kit::zoom::load(cc.storage);
        } else if let Some(z) = shot_zoom() {
            crate::kit::zoom::choose(z);
        }
        {
            let ctx = cc.egui_ctx.clone();
            crate::kit::native::watch_theme(move || {
                note_theme();
                ctx.request_repaint();
            });
        }
        let ctx = cc.egui_ctx.clone();
        let demo = opts.screenshot.is_some();
        crate::kit::perms::set_demo(demo);
        if let Some(u) = std::env::var("CMDMEOW_DEMO_UPDATE").ok().filter(|_| demo) {
            crate::kit::update::demo(&u);
        }
        // screenshots stay silent; otherwise sounds are on until switched off
        crate::kit::sound::set_on(!demo && cc.storage.and_then(|s| eframe::get_value(s, crate::kit::sound::STORAGE_KEY)).unwrap_or(true));
        super::panel::set_keep_open(!demo && cc.storage.and_then(|s| eframe::get_value(s, super::panel::KEEP_OPEN_KEY)).unwrap_or(false));
        crate::kit::native::set_show_in_menu_bar(demo || cc.storage.and_then(|s| eframe::get_value(s, crate::kit::native::SHOW_IN_MENU_BAR_KEY)).unwrap_or(true));
        crate::kit::native::set_show_in_dock(demo || cc.storage.and_then(|s| eframe::get_value(s, crate::kit::native::SHOW_IN_DOCK_KEY)).unwrap_or(true));
        // where CmdMeow lives; an older install without it keeps its menu bar switch
        if let Some(saved) = cc.storage.and_then(|s| eframe::get_value::<String>(s, super::place::PLACE_KEY)).filter(|_| !demo) {
            super::place::set(super::place::load(Some(saved)));
        }
        if !demo {
            glass::set_theme_choice(cc.storage.and_then(|s| eframe::get_value(s, glass::THEME_KEY)).unwrap_or(glass::DEFAULT_THEME));
        }
        if !demo {
            crate::kit::sound::prewarm();
        }
        let tools = crate::tools::all(&ToolEnv { ctx: ctx.clone(), demo });

        // the menu bar icon
        let (tx, tray_rx): (Sender<tray_icon::TrayIconEvent>, _) = std::sync::mpsc::channel();
        let c2 = ctx.clone();
        let tray_log = std::env::var_os("CMDMEOW_TRAY_LOG").is_some();
        if tray_log {
            crate::kit::native::log_left_clicks();
        }
        tray_icon::TrayIconEvent::set_event_handler(Some(move |e: tray_icon::TrayIconEvent| {
            if tray_log && !matches!(e, tray_icon::TrayIconEvent::Move { .. }) {
                eprintln!("[tray-log] tray event {e:?}");
            }
            let _ = tx.send(e);
            c2.request_repaint();
        }));
        let tray = if demo {
            None
        } else {
            tray_icon::TrayIconBuilder::new()
                .with_icon(tray_image())
                .with_icon_as_template(true)
                .with_tooltip("Cmd+Meow")
                .with_menu_on_left_click(false)
                .build()
                .ok()
        };
        // the icon is the cat's face (see kit::cat)
        #[cfg(target_os = "macos")]
        if let Some(item) = tray.as_ref().and_then(|t| t.ns_status_item()) {
            let saved = cc.storage.and_then(|s| eframe::get_value(s, crate::kit::cat::SWITCHES_KEY));
            let older = cc.storage.and_then(|s| eframe::get_value(s, crate::kit::cat::STORAGE_KEY));
            crate::kit::cat::start(saved, older, objc2::rc::Retained::as_ptr(&item) as *mut std::ffi::c_void);
        }
        let icon_rx = tray.as_ref().and_then(|t| {
            #[cfg(target_os = "macos")]
            let ptr = objc2::rc::Retained::as_ptr(&t.ns_status_item()?) as *mut std::ffi::c_void;
            #[cfg(not(target_os = "macos"))]
            let ptr: *mut std::ffi::c_void = { let _ = t; std::ptr::null_mut() };
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let c3 = ctx.clone();
            let on = crate::kit::native::watch_menu_icon_presses(ptr, move || {
                if std::env::var_os("CMDMEOW_TRAY_LOG").is_some() {
                    eprintln!("[tray-log] icon press");
                }
                let _ = tx.send(());
                c3.request_repaint();
            });
            on.then_some(rx)
        });
        let (etx, elsewhere_rx) = std::sync::mpsc::channel::<()>();
        if !demo {
            let c4 = ctx.clone();
            crate::kit::native::watch_clicks_elsewhere(move || {
                let _ = etx.send(());
                c4.request_repaint();
            });
        }

        // screenshots always use the default widgets
        let prefs: WidgetPrefs = if demo { None } else { cc.storage.and_then(|s| eframe::get_value(s, super::settings::STORAGE_KEY)) }.unwrap_or_default();
        let stored_off: Option<Vec<String>> = if demo { None } else { cc.storage.and_then(|s| eframe::get_value(s, super::settings::TOOLS_KEY)) };
        // a fresh install shows setup and starts with a few tools off
        let first_run = !demo && !super::onboard::done_marker().exists();
        if first_run && !cfg!(test) {
            std::thread::spawn(|| {
                // after the first frames, so setup opens without competing
                std::thread::sleep(std::time::Duration::from_secs(2));
                crate::tools::capture::warm_ocr();
            });
        }
        let tools_off: Vec<String> = match stored_off {
            Some(v) => v,
            None if first_run => super::onboard::off_at_first(tools.iter().map(|t| t.id())),
            None => Vec::new(),
        };
        // what macOS said about Screen Recording at launch (it only applies
        // a later grant after a restart)
        let _ = crate::kit::perms::screen_at_launch();
        // the window opens on the sidebar's first page (Clean section first)
        let page = tools.iter().position(|t| t.has_page() && t.section() == "Clean").or_else(|| tools.iter().position(|t| t.has_page())).unwrap_or(0);
        let mut app = App {
            tools,
            mode: Mode::Panel,
            page,
            demo,
            widgets: Vec::new(),
            tools_off,
            settings_open: false,
            settings_tab: 0,
            drag: None,
            edit_sel: None,
            widget_search: String::new(),
            gallery_pick: None,
            tray,
            tray_rx,
            icon_rx,
            elsewhere_rx,
            icon_lit: false,
            tray_title: String::new(),
            tray_shown: None,
            anchor: None,
            menu_screen: None,
            visible: true,
            had_focus: false,
            want_focus: None,
            icon_pressed: None,
            last_hide: Instant::now(),
            tray_stopped: None,
            app_open: false,
            app_asked: None,
            open_cover: None,
            app_drawn: None,
            theme_checked: None,
            app_focus: false,
            app_focus_until: None,
            dock_off_at: None,
            panel_hide_after_open: None,
            pending_shape: true,
            zoom_reshape: false,
            zoom_ask: None,
            panel_theme: None,
            panel_paint_asked: false,
            screenshot: opts.screenshot,
            frame: 0,
            debug_scale: None,
            toast: None,
            toast_fix: None,
            setup: first_run.then(|| super::onboard::Setup::new(super::onboard::saved_step())),
            perm_watch: Default::default(),
            cat_keys: None,
            cat_bound: false,
            // the menu bar app starts out of sight: the panel shows on a click
            // (or after setup's "Open panel" restart), never by itself
            start_hidden: !demo && !crate::kit::perms::launched_to_panel(),
            hold_panel: None,
            links: (!demo).then(|| crate::kit::url_scheme::Inbox::new("open", Some(ctx.clone()), open_link)),
            update_banner: false,
        };
        app.widgets = prefs.resolve(&app.available_widgets());
        for i in 0..app.tools.len() {
            if !app.tool_on(i) {
                app.tools[i].set_on(false);
            }
        }
        app.apply_view(&opts.view);
        // screenshots: CMDMEOW_STOPPED=capture,clipboard shows those tools as stopped after an error
        if let Some(v) = std::env::var_os("CMDMEOW_STOPPED") {
            let v = v.to_string_lossy().into_owned();
            for t in &app.tools {
                if v.split(',').any(|x| x.trim() == t.id()) {
                    super::tool::stop(t.id());
                }
            }
        }
        // setup is the app window's first state: nothing else opens before it
        if app.setup.is_some() && app.mode != Mode::Setup && app.screenshot.is_none() {
            app.app_open = true;
            app.app_focus = true;
        }
        crate::kit::native::set_dock_icon(app.mode == Mode::Window || app.app_open || demo);
        if !demo {
            crate::kit::native::install_window_menu();
        }
        app
    }

    /// Every widget any tool (or the shell) offers, as (key, shown by
    /// default, default size).
    pub fn available_widgets(&self) -> Vec<Avail> {
        let mut v: Vec<Avail> = Vec::new();
        for t in &self.tools {
            for w in t.widgets() {
                if let Some(b) = super::tool::spec_for(w, true) {
                    v.push((format!("{}{}", widget_key(t.id(), w.id), super::tool::BUTTON_SUFFIX), b.default_on, b.size));
                }
                if let Some(w) = super::tool::spec_for(w, false) {
                    v.push((widget_key(t.id(), w.id), w.default_on, w.size));
                }
            }
        }
        // the registry's preferred order first, the rest as the tools list them
        let rank = |k: &str| crate::tools::DEFAULT_WIDGET_ORDER.iter().position(|o| *o == k).unwrap_or(usize::MAX);
        v.sort_by_key(|(k, _, _)| rank(k));
        v
    }

    /// Spec and owner of a widget key; `None` owner means the shell.
    pub fn widget_spec(&self, key: &str) -> Option<(Option<usize>, WidgetSpec)> {
        let (tool, id) = key.split_once('/')?;
        let (id, button) = match id.strip_suffix(super::tool::BUTTON_SUFFIX) {
            Some(id) => (id, true),
            None => (id, false),
        };
        let i = self.tools.iter().position(|t| t.id() == tool)?;
        let spec = self.tools[i].widgets().into_iter().find(|w| w.id == id)?;
        Some((Some(i), super::tool::spec_for(spec, button)?))
    }

    pub fn save_widgets(&self, storage: &mut dyn eframe::Storage) {
        if !self.demo {
            eframe::set_value(storage, super::settings::STORAGE_KEY, &WidgetPrefs::from_entries(&self.widgets));
            eframe::set_value(storage, super::settings::TOOLS_KEY, &self.tools_off);
            eframe::set_value(storage, crate::kit::sound::STORAGE_KEY, &crate::kit::sound::on());
            eframe::set_value(storage, super::panel::KEEP_OPEN_KEY, &super::panel::keep_open());
            eframe::set_value(storage, crate::kit::native::SHOW_IN_DOCK_KEY, &crate::kit::native::show_in_dock());
            eframe::set_value(storage, crate::kit::native::SHOW_IN_MENU_BAR_KEY, &crate::kit::native::show_in_menu_bar());
            eframe::set_value(storage, super::place::PLACE_KEY, &super::place::get().key().to_string());
            eframe::set_value(storage, glass::THEME_KEY, &glass::theme_choice());
            eframe::set_value(storage, crate::kit::cat::SWITCHES_KEY, &crate::kit::cat::switches());
        }
    }

    /// Back to the default widgets in the default order.
    pub fn reset_widgets(&mut self) {
        self.widgets = WidgetPrefs::default().resolve(&self.available_widgets());
    }

    /// Whether the user left tool `i` on.
    pub fn tool_on(&self, i: usize) -> bool {
        self.tools.get(i).is_some_and(|t| !self.tools_off.iter().any(|id| id == t.id()))
    }

    pub fn set_tool_on(&mut self, i: usize, on: bool) {
        let id = self.tools[i].id().to_string();
        self.tools_off.retain(|x| *x != id);
        self.tools[i].set_on(on);
        if !on {
            self.tools_off.push(id);
        }
    }

    /// Open the window on Settings (`tools`: on the Tools tab).
    pub fn open_settings(&mut self, ctx: &egui::Context, tools: bool) {
        let page = self.page;
        self.open_window(ctx, page);
        self.settings_open = true;
        self.settings_tab = if tools { 1 } else { 0 };
    }

    /// `--view`: "panel", or whatever a tool recognizes.
    fn apply_view(&mut self, view: &str) {
        // "locked-<view>": the same view with Screen Recording, Full Disk Access
        // and Accessibility missing
        if let Some(rest) = view.strip_prefix("locked-") {
            use crate::kit::perms::{Perm, Status};
            self.perm_watch.demo = Some(Perm::SYSTEM.into_iter().map(|p| (p, if matches!(p, Perm::Screen | Perm::FullDisk | Perm::Accessibility) { Status::NotAsked } else { Status::Allowed })).collect());
            return self.apply_view(rest);
        }
        // "tools-off-<view>": the same view with Clipboard, Keep Awake and
        // AI Usage off (as after a setup that skipped them)
        if let Some(rest) = view.strip_prefix("tools-off-") {
            use crate::tools::{claude, clipboard, keep_awake};
            for i in 0..self.tools.len() {
                if [clipboard::ID, keep_awake::ID, claude::ID].contains(&self.tools[i].id()) {
                    self.set_tool_on(i, false);
                }
            }
            return self.apply_view(rest);
        }
        match view {
            "panel" => return,
            // the widget editor, with a widget selected / a search typed
            "edit" | "gallery" => {
                self.mode = Mode::Window;
                self.settings_open = true;
                self.settings_tab = 0;
                if view == "edit" {
                    self.edit_sel = Some("fan/fans".into());
                } else {
                    self.widget_search = "mem".into();
                }
                return;
            }
            // one widget alone at one size: "widget-system/devices@4:4"
            v if v.starts_with("widget-") => {
                if let Some((key, z)) = v["widget-".len()..].split_once('@').and_then(|(k, z)| Size::parse(z).map(|z| (k.to_string(), z))) {
                    for e in &mut self.widgets {
                        e.on = false;
                    }
                    super::settings::add_entry(&mut self.widgets, &key, z, None);
                }
                return;
            }
            // showcases of the sizes: the new tools, then the monitors
            "sizes" | "sizes2" => {
                for t in &mut self.tools {
                    t.demo_view("sizes");
                }
                let show: &[(&str, Size)] = if view == "sizes" {
                    &[("cleanup/clean", Size::S11), ("system/cpu", Size::S11), ("system/memory", Size::S12), ("fan/fans", Size::S14), ("capture/capture", Size::S14), ("keep_awake/card", Size::S12), ("clipboard/recent", Size::S24)]
                } else {
                    &[("system/health", Size::S24), ("lens/map", Size::S24), ("claude/limits", Size::S24), ("system/storage", Size::S11), ("system/memory", Size::S11), ("system/battery", Size::S12), ("fan/fans", Size::S44)]
                };
                for e in &mut self.widgets {
                    e.on = false;
                }
                for (k, z) in show {
                    super::settings::add_entry(&mut self.widgets, k, *z, None);
                }
                return;
            }
            // every widget that offers a size, at that size ("rows" is 1:4)
            "rows" | "all-s11" | "all-s12" | "all-s14" | "all-s24" | "all-s44" => {
                let z = match view {
                    "all-s11" => Size::S11,
                    "all-s12" => Size::S12,
                    "all-s24" => Size::S24,
                    "all-s44" => Size::S44,
                    _ => Size::S14,
                };
                for t in &mut self.tools {
                    t.demo_view("sizes");
                }
                for e in &mut self.widgets {
                    e.on = false;
                }
                let keys: Vec<String> = self.tools.iter().flat_map(|t| t.widgets().into_iter().filter(|w| w.sizes.contains(&z)).map(|w| super::settings::widget_key(t.id(), w.id)).collect::<Vec<_>>()).collect();
                // CMDMEOW_DEMO_SKIP=n: the widgets after the first n, for a size
                // whose widgets don't all fit one panel
                let skip = std::env::var("CMDMEOW_DEMO_SKIP").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
                for k in keys.into_iter().skip(skip) {
                    super::settings::add_entry(&mut self.widgets, &k, z, None);
                }
                return;
            }
            // first-run setup, one step each
            "setup" | "setup-theme" | "setup-place" | "setup-tools" | "setup-tools-all" | "setup-tools-preview" | "setup-clean" | "setup-capture" | "setup-voice" | "setup-watch" | "setup-dev" | "setup-perms" | "setup-crash" | "setup-ready" => {
                self.mode = Mode::Setup;
                use crate::kit::perms::{Perm, Status};
                self.perm_watch.demo = Some([(Perm::Screen, Status::Allowed), (Perm::Accessibility, Status::Allowed), (Perm::FullDisk, Status::NotAsked), (Perm::SystemEvents, Status::Denied), (Perm::Microphone, Status::Allowed)].into_iter().collect());
                // a few goals picked ("setup-tools" shows none, as a fresh install);
                // the full list with a few more
                use crate::tools::*;
                let mut picked = vec![cleanup::ID, lens::ID, uninstaller::ID, clipboard::ID, capture::ID, capture::VIDEO_ID, capture::SHARING_ID];
                // CMDMEOW_DEMO_PICK=watch: only "Watch my Mac" picked
                if std::env::var("CMDMEOW_DEMO_PICK").as_deref() == Ok("watch") {
                    picked = vec![system::ID, startup::ID, displays::ID];
                }
                // the goal screens: every goal picked, so each has its screen
                // (and the dots show them all); CMDMEOW_PICK=clean,capture… narrows it
                let goal_view = matches!(view, "setup-clean" | "setup-capture" | "setup-voice" | "setup-watch" | "setup-dev") || std::env::var("CMDMEOW_PICK").is_ok();
                if goal_view {
                    self.perm_watch.demo = Some([(Perm::Screen, Status::NotAsked), (Perm::Accessibility, Status::NotAsked), (Perm::FullDisk, Status::NotAsked), (Perm::SystemEvents, Status::NotAsked), (Perm::Microphone, Status::Allowed), (Perm::Camera, Status::NotAsked)].into_iter().collect());
                    let pick = std::env::var("CMDMEOW_PICK").unwrap_or_else(|_| if view == "setup-watch" { "clean,capture,voice,watch,dev".into() } else { "clean,capture,voice,dev".into() });
                    let mut ids: Vec<&str> = Vec::new();
                    for g in pick.split(',') {
                        ids.extend_from_slice(match g {
                            "clean" => &[cleanup::ID, lens::ID, uninstaller::ID][..],
                            "capture" => &[capture::ID, capture::VIDEO_ID, capture::SHARING_ID][..],
                            "clip" => &[clipboard::ID][..],
                            "voice" => &[dictation::ID][..],
                            "watch" => &[system::ID, startup::ID, displays::ID][..],
                            "dev" => &[claude::ID, keep_awake::ID][..],
                            _ => &[][..],
                        });
                    }
                    for i in 0..self.tools.len() {
                        let id = self.tools[i].id();
                        self.set_tool_on(i, ids.contains(&id));
                    }
                    let step = super::onboard::view_step(self, view);
                    self.setup = Some(super::onboard::Setup::new(step));
                    return;
                }
                let all = view == "setup-tools-all";
                let more = [dictation::ID, system::ID];
                for i in 0..self.tools.len() {
                    let id = self.tools[i].id();
                    // the models step only exists with Dictation on
                    // AI Usage on: the Sign-ins step (3a) shows
                    let on = (view != "setup-tools" && picked.contains(&id)) || (all && more.contains(&id));
                    self.set_tool_on(i, on);
                }
                // which steps exist depends on the tools just switched on
                let step = super::onboard::view_step(self, view);
                self.setup = Some(super::onboard::Setup::new(step));
                if all || view == "setup-tools-preview" {
                    let mut s = super::onboard::Setup::new(super::onboard::view_step(self, "setup-tools"));
                    s.all_tools = all;
                    self.setup = Some(s);
                }
                return;
            }
            "fda-help" => {
                self.mode = Mode::FdaHelp;
                return;
            }
            "customize" | "settings-tools" | "settings-general" | "settings-ai" | "settings-ai-check" | "settings-cat" | "settings-about" => {
                self.mode = Mode::Window;
                self.settings_open = true;
                self.settings_tab = match view {
                    "customize" => 0,
                    "settings-tools" => 1,
                    "settings-ai" => 3,
                    "settings-ai-check" => 4,
                    "settings-cat" => 5,
                    "settings-about" => 6,
                    _ => 2,
                };
                return;
            }
            _ => {}
        }
        for i in 0..self.tools.len() {
            match self.tools[i].demo_view(view) {
                Some(View::Page) => {
                    self.mode = Mode::Window;
                    self.page = i;
                    return;
                }
                None => {}
            }
        }
        eprintln!("unknown --view {view:?}; showing the panel");
    }

    pub fn tool_index(&self, id: &str) -> Option<usize> {
        self.tools.iter().position(|t| t.id() == id)
    }

    pub fn page_tools(&self) -> Vec<usize> {
        (0..self.tools.len()).filter(|&i| self.tools[i].has_page() && self.tool_on(i)).collect()
    }

    /// The toast at the bottom of `full`: a line, and with a fix (P11) a
    /// state dot and one Primary button that opens the place to allow it.
    fn draw_toast(&mut self, ui: &mut egui::Ui, full: Rect) {
        let Some((msg, at)) = &self.toast else { return };
        let keep = if self.toast_fix.is_some() { 8.0 } else { 3.0 };
        if at.elapsed().as_secs_f32() >= keep {
            self.toast = None;
            self.toast_fix = None;
            return;
        }
        let p = ui.painter().clone();
        let g = p.layout_no_wrap(msg.clone(), font(13.0), TEXT());
        let label = self.toast_fix.as_ref().map(|f| f.label());
        let bw = label.map(|l| glass::button_width(&p, l, glass::BTN_PRIMARY)).unwrap_or(0.0);
        // dot 8 + 8, text, 12, button, 6 from the edge
        let (lead, tail) = if label.is_some() { (14.0 + 8.0 + 8.0, 12.0 + bw + 6.0) } else { (14.0, 14.0) };
        let h = if label.is_some() { 40.0 } else { g.size().y + 16.0 };
        let r = Rect::from_center_size(Pos2::new(full.center().x, full.bottom() - 40.0), Vec2::new(lead + g.size().x + tail, h));
        glass::float_shadow(&p, r, r.height() / 2.0, 1.0);
        p.rect_filled(r, r.height() / 2.0, POPOVER());
        p.rect_stroke(r, r.height() / 2.0, egui::Stroke::new(1.0, glass::POPOVER_EDGE()), egui::StrokeKind::Inside);
        if label.is_some() {
            p.circle_filled(Pos2::new(r.left() + 14.0 + 4.0, r.center().y), 4.0, glass::AMBER());
        }
        p.galley(Pos2::new(r.left() + lead, r.center().y - g.size().y / 2.0), g, TEXT());
        if let Some(l) = label {
            let br = Rect::from_min_max(Pos2::new(r.right() - 6.0 - bw, r.center().y - 14.0), Pos2::new(r.right() - 6.0, r.center().y + 14.0));
            if glass::pill_button(ui, br, l, glass::BTN_PRIMARY, true).clicked() {
                if let Some(f) = self.toast_fix.take() {
                    f.go();
                }
                self.toast = None;
                return;
            }
        }
        ui.ctx().request_repaint();
    }

    /// A fresh per-frame context for tools.
    pub fn cx(&self) -> Cx {
        Cx::new()
    }

    /// Carry out what tools asked for this frame.
    pub fn run_actions(&mut self, ctx: &egui::Context, cx: &mut Cx) {
        if let Some(t) = crate::kit::toast::take() {
            self.toast = Some((t.msg, Instant::now()));
            self.toast_fix = t.fix;
        }
        for a in cx.take_actions() {
            match a {
                Action::OpenPage { tool, route } => {
                    if let Some(i) = self.tool_index(&tool).filter(|&i| self.tools[i].has_page()) {
                        let t = &mut self.tools[i];
                        let _ = super::tool::guard(t.id(), || t.open_page(&route));
                        self.open_window(ctx, i);
                    }
                }
                Action::HidePanel => {
                    if !super::panel::keep_open() && self.mode == Mode::Panel && self.visible && self.screenshot.is_none() {
                        self.hide(ctx);
                    }
                }
                Action::Toast(msg) => {
                    self.toast = Some((msg, Instant::now()));
                    self.toast_fix = None;
                }
                Action::Quit => self.quit(ctx),
                Action::Restart => {
                    // the system's own "Restart now?" dialog; macOS may refuse
                    // the Apple event (Automation off), so say so
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        // -128: the person pressed Cancel in that dialog
                        if let Err(e) = crate::kit::macos::osascript("tell application \"loginwindow\" to «event aevtrrst»") {
                            if crate::kit::macos::not_authorized(&e) {
                                crate::kit::toast::needs(ts!("app.automation_access"), crate::kit::toast::Fix::Url(crate::kit::toast::AUTOMATION));
                                ctx.request_repaint();
                            } else if e != "Cancelled" {
                                later_toast(&ctx, ts!("app.cant_restart"));
                            }
                        }
                    });
                }
                Action::EmptyTrash => {
                    if crate::kit::native::confirm(ts!("app.empty_trash_q"), ts!("app.empty_trash_why"), ts!("app.empty_trash")) {
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            match crate::kit::macos::osascript("tell application \"Finder\" to empty trash") {
                                Ok(_) => later_toast(&ctx, ts!("app.trash_emptied")),
                                Err(e) if crate::kit::macos::not_authorized(&e) => {
                                    crate::kit::toast::needs(ts!("app.finder_access"), crate::kit::toast::Fix::Url(crate::kit::toast::AUTOMATION));
                                    ctx.request_repaint();
                                }
                                Err(_) => later_toast(&ctx, ts!("app.cant_empty")),
                            }
                        });
                    }
                }
            }
        }
    }

    /// The panel's height for its current widgets, before the screen limit.
    fn panel_height(&self) -> f32 {
        let content = super::panel::content_height(self);
        super::panel::HEADER + content + super::panel::banner_h() + super::panel::FOOTER
    }

    pub fn max_panel_height(&self, ctx: &egui::Context) -> f32 {
        max_panel_height(self.panel_screen(ctx))
    }

    /// Where the panel may go: below the menu bar of the icon's display.
    /// Before the icon has said where it is, the window's display.
    fn panel_screen(&self, ctx: &egui::Context) -> Rect {
        self.menu_screen.unwrap_or_else(|| {
            let screen = ctx.input(|i| i.viewport().monitor_size).filter(|s| s.x > 100.0).unwrap_or(Vec2::new(1512.0, 982.0));
            Rect::from_min_max(Pos2::new(0.0, 24.0), screen.to_pos2())
        })
    }

    /// Ask the menu bar icon where it is now (the displays may have moved,
    /// or the icon moved to another display). False while it can't say.
    fn read_menu_icon(&mut self) -> bool {
        // the item stays alive (held here) while its pointer is read
        #[cfg(target_os = "macos")]
        let Some(item) = self.tray.as_ref().and_then(|t| t.ns_status_item()) else { return false };
        #[cfg(target_os = "macos")]
        let place = crate::kit::native::menu_icon_place(objc2::rc::Retained::as_ptr(&item) as *mut std::ffi::c_void);
        #[cfg(not(target_os = "macos"))]
        let place = crate::kit::native::menu_icon_place(std::ptr::null_mut());
        let Some(place) = place else { return false };
        // native points: the panel's own points are those over its zoom
        let z = crate::kit::zoom::of(egui::ViewportId::ROOT);
        let (icon, visible) = (scale_rect(place.icon, 1.0 / z), scale_rect(place.visible, 1.0 / z));
        self.anchor = Some(Pos2::new(icon.center().x, icon.max.y));
        self.menu_screen = Some(visible);
        true
    }

    pub fn window_size(&self, ctx: &egui::Context) -> Vec2 {
        match self.mode {
            Mode::Panel => {
                Vec2::new(m::PANEL_WIDTH, self.panel_height().min(self.max_panel_height(ctx)))
            }
            // screenshots: CMDMEOW_SHOT_W=<pt> (or "min") checks narrow windows
            // (CMDMEOW_SHOT_H=<pt> checks tall windows)
            Mode::Window => {
                let h = std::env::var("CMDMEOW_SHOT_H").ok().filter(|_| self.screenshot.is_some()).and_then(|v| v.parse::<f32>().ok()).unwrap_or(m::APP_HEIGHT);
                match std::env::var("CMDMEOW_SHOT_W").ok().filter(|_| self.screenshot.is_some()) {
                    Some(w) => Vec2::new(if w == "min" { Self::min_app_width() } else { w.parse().unwrap_or(m::APP_WIDTH).max(Self::min_app_width()) }, h),
                    None => Vec2::new(m::APP_WIDTH, h),
                }
            }
            // setup shows in the app window: screenshots at its size
            // (CMDMEOW_SHOT_W / CMDMEOW_SHOT_H=<pt> check other window sizes)
            Mode::Setup => {
                let pt = |k: &str, d: f32| std::env::var(k).ok().filter(|_| self.screenshot.is_some()).and_then(|v| v.parse().ok()).unwrap_or(d);
                Vec2::new(pt("CMDMEOW_SHOT_W", m::APP_WIDTH), pt("CMDMEOW_SHOT_H", m::APP_HEIGHT))
            }
            Mode::FdaHelp => Vec2::new(360.0, 132.0),
        }
    }

    /// Where the panel's top-left corner goes: under the menu bar icon,
    /// kept on screen.
    fn panel_pos(&self, ctx: &egui::Context, size: Vec2) -> Pos2 {
        panel_place(self.anchor, self.panel_screen(ctx), size)
    }

    /// The panel drifted from its spot (macOS moves it down 26 pt now and
    /// then, as it shows or the theme switches): put it back. Checked every
    /// pass the panel is on screen; it's an input read and a compare.
    fn keep_panel_in_place(&mut self, ctx: &egui::Context) {
        if self.mode != Mode::Panel || !self.visible || self.screenshot.is_some() || self.pending_shape {
            return;
        }
        let Some(at) = ctx.input(|i| i.viewport().outer_rect) else { return };
        let want = self.panel_pos(ctx, self.window_size(ctx));
        // only a drop straight down: a panel macOS placed elsewhere on
        // purpose (another display) is left where it is
        if (at.min.x - want.x).abs() <= 2.0 && (at.min.y - want.y).abs() > 2.0 {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::OuterPosition(want));
            // look again next frame: the move shows when the window reports it
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// The panel opened by itself (after setup's restart), before any click
    /// on the menu bar icon said where the icon is: ask the icon.
    fn find_tray_anchor(&mut self, ctx: &egui::Context) {
        if self.anchor.is_some() || self.mode != Mode::Panel || !self.visible {
            return;
        }
        // right after launch the icon isn't in the menu bar yet (it sits
        // at the screen's bottom-left): ask again in a moment
        if !self.read_menu_icon() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        self.pending_shape = true;
    }

    /// Resize/move the window for the current mode.
    pub fn reshape(&mut self, ctx: &egui::Context) {
        let size = self.window_size(ctx);
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::InnerSize(size));
        if self.screenshot.is_some() {
            return;
        }
        let screen = ctx.input(|i| i.viewport().monitor_size).unwrap_or(Vec2::new(1512.0, 982.0));
        match self.mode {
            Mode::Panel => {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::OuterPosition(self.panel_pos(ctx, size)));
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                // the app window may still be open (or minimized) behind the
                // panel: it keeps its Dock icon. Dropping it made macOS pull
                // a minimized window back up, and an open one look quit
                crate::kit::native::set_dock_icon(self.app_open || self.setup.is_some());
            }
            Mode::Window | Mode::Setup | Mode::FdaHelp => {
                let pos = Pos2::new(((screen.x - size.x) / 2.0).max(0.0), ((screen.y - size.y) / 2.0).max(30.0));
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::OuterPosition(pos));
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
                crate::kit::native::set_dock_icon(true);
            }
        }
    }

    /// ⌘+ / ⌘− / ⌘0 (the panel's here; the app window takes its own in
    /// its pass), then the panel and the app window follow the chosen step.
    /// Each keeps its size in points, so it grows or shrinks on screen.
    fn follow_zoom(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        use crate::kit::zoom;
        if (self.screenshot.is_some() || self.demo) && shot_zoom().is_none() {
            return;
        }
        let panel_ask = if self.mode == Mode::Panel && self.visible { zoom::take_keys(ctx) } else { None };
        if let Some(ask) = panel_ask.or(self.zoom_ask.take()) {
            self.ask_zoom(ctx, ask, frame);
        }
        // the largest step the screen fits (a smaller display than the one
        // the step was picked on)
        let screen = ctx.input(|i| i.viewport().monitor_size).filter(|s| s.x > 100.0).map(|s| s * zoom::of(egui::ViewportId::ROOT));
        let target = match screen {
            Some(s) => zoom::chosen().min(zoom::max_fitting(Self::min_app_size(), s)),
            None => zoom::applied(),
        };
        // the app window, read before its zoom changes: it keeps these points
        let app_info = ctx.input(|i| i.raw.viewports.get(&zoom::app_id()).cloned());
        if eframe::set_viewport_zoom(egui::ViewportId::ROOT, target).is_some() || target != zoom::applied() {
            zoom::set_applied(target);
            crate::kit::native::zoom_glass(egui::ViewportId::ROOT, target as f64);
            crate::kit::spin::rezoom(egui::ViewportId::ROOT);
            // the same points, so a larger window; placed again next pass,
            // once the panel's input is in the new points
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::InnerSize(self.window_size(ctx)));
            self.zoom_reshape = self.mode == Mode::Panel;
            ctx.request_repaint();
        }
        // also a fresh app window (made at 100 %): it gets the zoom the
        // first pass it's there
        // (not before it has a size: without one it couldn't be given its
        // points back, and would show the layout squeezed)
        if let Some(info) = app_info.as_ref().filter(|v| v.inner_rect.is_some()) {
            if let Some(was) = eframe::set_viewport_zoom(zoom::app_id(), target) {
                crate::kit::native::zoom_glass(zoom::app_id(), target as f64);
                crate::kit::spin::rezoom(zoom::app_id());
                Self::resize_app_for_zoom(ctx, info, was, target);
                ctx.request_repaint();
            }
        }
    }

    /// The step after `ask`, at most what the screen fits; saved.
    fn ask_zoom(&mut self, ctx: &egui::Context, ask: crate::kit::zoom::Ask, frame: &mut eframe::Frame) {
        use crate::kit::zoom;
        let screen = ctx.input(|i| i.viewport().monitor_size).filter(|s| s.x > 100.0).map(|s| s * zoom::of(egui::ViewportId::ROOT));
        let max = screen.map_or(zoom::STEPS[zoom::STEPS.len() - 1], |s| zoom::max_fitting(Self::min_app_size(), s));
        zoom::choose(zoom::next(zoom::applied(), ask, max));
        if let Some(s) = frame.storage_mut() {
            zoom::save(s);
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    /// The app window at its narrowest and shortest, in points.
    fn min_app_size() -> Vec2 {
        Vec2::new(Self::min_app_width(), APP_MIN_HEIGHT)
    }

    /// The app window's zoom went from `was` to `z`: give it back the points
    /// it had (a fresh window: the ones it was made with), as far as the
    /// screen fits, and keep it on screen. `info` is from before the change.
    fn resize_app_for_zoom(ctx: &egui::Context, info: &egui::ViewportInfo, was: f32, z: f32) {
        let id = crate::kit::zoom::app_id();
        let Some(inner) = info.inner_rect else { return };
        let min = Self::min_app_size();
        let mut size = inner.size().max(min);
        // native points from here on (the window's points times its zoom)
        if let Some(screen) = info.monitor_size.filter(|s| s.x > 100.0).map(|s| s * was) {
            size = size.min((screen - Vec2::new(0.0, 60.0)) / z).max(min);
            // the window grows to the right and down: keep it on its display
            // (positions are on the main display's space; one on another
            // display is left where it is)
            if let Some(outer) = info.outer_rect {
                let at = outer.min.to_vec2() * was;
                let keep = |a: f32, len: f32, end: f32| if a >= 0.0 && a < end && a + len > end { (end - len).max(0.0) } else { a };
                let moved = Vec2::new(keep(at.x, size.x * z, screen.x), keep(at.y, size.y * z, screen.y));
                if moved != at {
                    ctx.send_viewport_cmd_to(id, ViewportCommand::OuterPosition((moved / z).to_pos2()));
                }
            }
        }
        ctx.send_viewport_cmd_to(id, ViewportCommand::MinInnerSize(min));
        ctx.send_viewport_cmd_to(id, ViewportCommand::InnerSize(size));
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        self.visible = true;
        self.had_focus = false;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Visible(true));
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Focus);
        crate::kit::native::activate();
        self.light_icon();
    }

    #[track_caller]
    pub fn hide(&mut self, ctx: &egui::Context) {
        if crate::kit::fs::is_dev() && self.visible {
            // which of the many hide paths fired (a panel that closed by itself)
            let at = std::panic::Location::caller();
            eprintln!("[panel] hide from {}:{} (had focus {}, since hide {} ms)", at.file(), at.line(), self.had_focus, self.last_hide.elapsed().as_millis());
        }
        self.visible = false;
        self.last_hide = Instant::now();
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Visible(false));
        self.light_icon();
    }

    /// When the panel last hid.
    pub fn last_hide(&self) -> Instant {
        self.last_hide
    }

    /// Open the full app in its own normal window on a tool's page; the menu
    /// panel steps aside.
    pub fn open_window(&mut self, ctx: &egui::Context, page: usize) {
        self.page = page;
        self.settings_open = false;
        if self.screenshot.is_some() {
            return;
        }
        self.ask_app_window();
        crate::kit::native::set_dock_icon(true);
        if self.visible {
            self.panel_hide_after_open = Some(Instant::now());
            ctx.request_repaint();
        }
    }

    /// Bring the app window up. Only a window that isn't open yet gets the
    /// open cover: over one already on screen it blanked the window for
    /// 0.6 s on each menu bar click during setup (the app looked closed,
    /// then came back).
    fn ask_app_window(&mut self) {
        if !self.app_open {
            self.app_asked = Some(Instant::now());
        }
        self.app_open = true;
        self.app_focus = true;
    }

    pub fn open_panel(&mut self, ctx: &egui::Context) {
        if crate::kit::fs::is_dev() {
            eprintln!("[panel] open (app window open {})", self.app_open);
        }
        self.mode = Mode::Panel;
        self.read_menu_icon();
        crate::kit::native::panel_follows_spaces(egui::ViewportId::ROOT);
        self.reshape(ctx);
        self.show(ctx);
    }

    fn handle_tray(&mut self, ctx: &egui::Context) {
        let watched = self.icon_rx.is_some();
        while let Ok(ev) = self.tray_rx.try_recv() {
            if std::env::var_os("CMDMEOW_TRAY_LOG").is_some() && !matches!(ev, tray_icon::TrayIconEvent::Move { .. }) {
                eprintln!("[tray-log] handle_tray {ev:?} visible {} mode {:?} since hide {} ms setup {}", self.visible, self.mode, self.last_hide.elapsed().as_millis(), self.setup.is_some());
            }
            if watched {
                continue;
            }
            if let tray_icon::TrayIconEvent::Click { rect, button: tray_icon::MouseButton::Left, button_state: tray_icon::MouseButtonState::Up, .. } = ev {
                if !self.read_menu_icon() {
                    // the click's rect is in the icon display's pixels
                    let ppp = ctx.input(|i| i.viewport().native_pixels_per_point).unwrap_or(2.0);
                    let cx = (rect.position.x + rect.size.width as f64 / 2.0) as f32 / ppp;
                    let bottom = (rect.position.y + rect.size.height as f64) as f32 / ppp;
                    self.anchor = Some(Pos2::new(cx, bottom));
                }
                self.icon_clicked(ctx);
            }
        }
        let mut presses = 0;
        if let Some(rx) = &self.icon_rx {
            while rx.try_recv().is_ok() {
                presses += 1;
            }
        }
        if presses > 0 {
            self.icon_pressed = Some(Instant::now());
        }
        // each press toggles (two quick clicks: open, then close)
        for _ in 0..presses {
            self.read_menu_icon();
            self.icon_clicked(ctx);
        }
        // a press in another app: hide the panel, as a popover does
        let mut elsewhere = false;
        while self.elsewhere_rx.try_recv().is_ok() {
            elsewhere = true;
        }
        // the icon press itself, seen once more as a press elsewhere: not one
        if elsewhere && self.icon_pressed.is_some_and(|t| t.elapsed() < ICON_PRESS_ECHO) {
            if crate::kit::fs::is_dev() {
                eprintln!("[panel] press elsewhere ignored: the icon press itself");
            }
            elsewhere = false;
        }
        if elsewhere && !super::panel::keep_open() && self.hold_panel.is_none() && self.mode == Mode::Panel && self.visible && self.screenshot.is_none() && self.panel_hide_after_open.is_none() {
            if std::env::var_os("CMDMEOW_TRAY_LOG").is_some() {
                eprintln!("[tray-log] click elsewhere: hide panel");
            }
            self.hide(ctx);
        }
    }

    /// The icon looks pressed while the panel is open.
    fn light_icon(&mut self) {
        let want = self.visible && self.mode == Mode::Panel && self.screenshot.is_none();
        if want == self.icon_lit {
            return;
        }
        self.icon_lit = want;
        #[cfg(target_os = "macos")]
        if let Some(item) = self.tray.as_ref().and_then(|t| t.ns_status_item()) {
            crate::kit::native::set_menu_icon_lit(objc2::rc::Retained::as_ptr(&item) as *mut std::ffi::c_void, want);
        }
    }

    /// A click on the menu bar icon: show or hide the panel.
    fn icon_clicked(&mut self, ctx: &egui::Context) {
        if std::env::var_os("CMDMEOW_TRAY_LOG").is_some() {
            eprintln!("[tray-log] icon clicked: visible {} mode {:?} since hide {} ms setup {}", self.visible, self.mode, self.last_hide.elapsed().as_millis(), self.setup.is_some());
        }
        // while recording, the click stops it (the clock is in the menu
        // bar) and the panel stays as it was
        if self.tray_stopped.is_some_and(|t| t.elapsed().as_millis() < 400) {
            return;
        }
        if self.setup.is_none() {
            for i in 0..self.tools.len() {
                if self.tool_on(i) && self.tools[i].tray_clicked() {
                    self.tray_stopped = Some(Instant::now());
                    return;
                }
            }
        }
        let just_hid = self.last_hide.elapsed().as_millis() < 350;
        if self.setup.is_none() && super::onboard::is_done() && super::place::get().notch() {
            // the widgets live in the notch: the icon just opens the app
            super::panel::open_app(self, ctx);
            return;
        }
        if self.setup.is_some() && self.mode == Mode::Panel {
            // until setup is finished the menu bar only leads back to it
            self.open_setup_window(ctx);
        } else if self.visible && self.mode == Mode::Panel {
            self.hide(ctx);
        } else if !just_hid || self.mode == Mode::Window {
            self.open_panel(ctx);
            self.want_focus = Some(Instant::now());
        }
    }

    fn update_tray_title(&mut self) {
        let Some(tray) = &self.tray else { return };
        // until setup is finished the menu bar says so (and a click opens setup)
        let title = if self.setup.is_some() || !super::onboard::is_done() {
            ts!("app.finish_setup").to_string()
        } else {
            self.tools.iter().enumerate().filter(|(i, _)| self.tool_on(*i)).find_map(|(_, t)| t.tray_title()).unwrap_or_default()
        };
        // Settings › General "Show in menu bar" off hides the icon, except
        // for a title (setup not done, the recording clock)
        // (macOS remembers a hidden item across launches: the first frame
        // always sets it)
        let show = crate::kit::native::show_in_menu_bar() || !title.is_empty();
        if self.tray_shown != Some(show) {
            #[cfg(target_os = "macos")]
            if let Some(item) = tray.ns_status_item() {
                crate::kit::native::set_menu_icon_visible(objc2::rc::Retained::as_ptr(&item) as *mut std::ffi::c_void, show);
            }
            self.tray_shown = Some(show);
        }
        if title != self.tray_title {
            // tray-icon's set_title(None) leaves the old text on macOS (the
            // recording clock stayed after a stop); an empty title clears it
            tray.set_title(Some(&title));
            self.tray_title = title;
        }
    }
}

/// `cmdmeow://open/disk-map` → ("disk-map", ""); `open/capture/history` →
/// ("capture", "history"). The tool is matched later, when the tools are known.
fn open_link(action: &str) -> Option<(String, String)> {
    let (tool, route) = action.split_once('/').unwrap_or((action, ""));
    (!tool.is_empty()).then(|| (tool.to_string(), route.to_string()))
}

/// A tool named in a link: its id (`keep_awake`) or its name written as a
/// link (`keep-awake`, `disk-map`, `mac-health`).
fn link_matches(id: &str, name: &str, wanted: &str) -> bool {
    let slug = |s: &str| s.to_ascii_lowercase().replace([' ', '_'], "-");
    slug(id) == slug(wanted) || slug(name) == slug(wanted)
}

impl App {
    /// Open the window where a `cmdmeow://open/…` link points. `settings`
    /// opens Settings; a tool that's off or has no page is ignored.
    fn follow_links(&mut self, ctx: &egui::Context) {
        let Some(links) = &self.links else { return };
        for (tool, route) in links.take() {
            if tool == "settings" {
                self.open_settings(ctx, route == "tools");
                continue;
            }
            // the app opened again while running (Finder, Spotlight, Dock):
            // show the window, so it is reachable with the menu bar icon hidden
            if tool == "window" {
                if self.setup.is_some() {
                    self.open_setup_window(ctx);
                } else {
                    let page = self.page;
                    self.open_window(ctx, page);
                }
                continue;
            }
            let found = (0..self.tools.len()).find(|&i| link_matches(self.tools[i].id(), self.tools[i].name(), &tool));
            match found.filter(|&i| self.tool_on(i) && self.tools[i].has_page()) {
                Some(i) => {
                    let t = &mut self.tools[i];
                    let _ = super::tool::guard(t.id(), || t.open_page(&route));
                    self.open_window(ctx, i);
                }
                None => eprintln!("[url] no tool page \"{tool}\" to open"),
            }
        }
    }
}

impl App {
    /// The cat's tidy shortcut: bound while its switch is on.
    fn cat_tidy_key(&mut self, ctx: &egui::Context) {
        use crate::kit::cat;
        if self.demo {
            return;
        }
        let want = cat::tidy_on();
        if want != self.cat_bound {
            if self.cat_keys.is_none() {
                self.cat_keys = crate::kit::hotkeys::Keys::new(ctx.clone());
            }
            if let Some(keys) = self.cat_keys.as_mut() {
                if want {
                    let failed = keys.apply(&[(false, cat::tidy_shortcut()), (true, cat::put_back_shortcut())]);
                    if let Some((_, e)) = failed.first() {
                        eprintln!("[cat] tidy shortcut: {e}");
                    }
                    // Settings › Cat shows it on the shortcut
                    cat::set_key_error(failed.first().map(|(_, e)| e.clone()));
                } else {
                    keys.clear();
                }
            }
            self.cat_bound = want;
        }
        if self.cat_bound {
            for back in self.cat_keys.as_ref().map(|k| k.poll()).unwrap_or_default() {
                if back {
                    cat::put_back();
                } else {
                    cat::tidy();
                }
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        crate::kit::repaint_log::begin(ctx);
        crate::kit::url_scheme::after_launch();
        self.follow_links(ctx);
        // the cat's switches changed (in Settings, or it showed a reaction for the first time)
        if crate::kit::cat::take_unsaved() {
            if let Some(s) = frame.storage_mut() {
                self.save_widgets(s);
            }
        }
        self.cat_tidy_key(ctx);
        crate::kit::update::tick();
        if crate::kit::update::take_restart() {
            self.quit(ctx);
            return;
        }
        // the update notice came or went: the panel changes height
        let banner = crate::kit::update::banner();
        if banner != self.update_banner {
            self.update_banner = banner;
            self.pending_shape = true;
        }
        // tools poll their background work; some need frames while hidden
        let mut tools_need_frames = false;
        for i in 0..self.tools.len() {
            if self.tool_on(i) {
                let t = &mut self.tools[i];
                tools_need_frames |= super::tool::guard(t.id(), || t.tick(ctx)).unwrap_or(false);
            }
        }
        // a tool that stopped after an error lets go of what it holds system-wide
        for id in super::tool::newly_broken() {
            if let Some(t) = self.tools.iter_mut().find(|t| t.id() == id) {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| t.set_on(false)));
            }
        }
        // the app window is drawn inside the hidden root window's pass; once
        // it's on screen eframe runs that pass for it anyway. Asking again
        // every pass was a loop: each ask is itself a repaint request, so a
        // still window drew 10 times a second
        let app_drawing = self.app_drawn.is_some_and(|t| t.elapsed().as_millis() < 1500);
        if ((self.app_open || self.setup.is_some()) && !app_drawing || tools_need_frames) && !self.visible {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
        // background work slows down and stops asking for frames while
        // neither the panel nor the window is on screen (a tool's own small
        // windows, like a pinned capture, show none of it); this heartbeat
        // still runs the ticks and keeps the menu-bar title current
        if let Some(at) = self.dock_off_at {
            const DOCK_OFF_AFTER: std::time::Duration = std::time::Duration::from_millis(300);
            if self.app_open {
                self.dock_off_at = None;
            } else if at.elapsed() >= DOCK_OFF_AFTER {
                self.dock_off_at = None;
                crate::kit::native::set_dock_icon(false);
            } else {
                ctx.request_repaint_after(DOCK_OFF_AFTER - at.elapsed());
            }
        }
        let on_screen = self.visible || self.app_open || self.setup.is_some() || super::notch::is_open();
        crate::kit::activity::set_visible(on_screen);
        if !on_screen {
            ctx.request_repaint_after(HIDDEN_HEARTBEAT);
        }
        if self.start_hidden {
            self.start_hidden = false;
            self.hide(ctx);
        }
        self.handle_tray(ctx);
        self.light_icon();
        self.find_tray_anchor(ctx);
        self.update_tray_title();
        if std::mem::take(&mut self.zoom_reshape) && self.mode == Mode::Panel {
            self.read_menu_icon();
            self.pending_shape = true;
        }
        if self.pending_shape {
            self.pending_shape = false;
            self.reshape(ctx);
        }
        self.keep_panel_in_place(ctx);
        self.follow_zoom(ctx, frame);
        // closing the window keeps the app in the menu bar
        if ctx.input(|i| i.viewport().close_requested()) && self.screenshot.is_none() && !QUIT.load(std::sync::atomic::Ordering::SeqCst) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide(ctx);
        }
        // the panel behaves like a popover: it hides when you click elsewhere
        let focused = ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            self.had_focus = true;
        }
        if let Some(at) = self.want_focus {
            if !self.visible || self.mode != Mode::Panel || focused == Some(true) || at.elapsed().as_millis() > 1500 {
                self.want_focus = None;
            } else {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Focus);
                crate::kit::native::activate();
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
        if let Some(at) = self.hold_panel {
            if at.elapsed().as_millis() > 1500 {
                self.hold_panel = None;
            } else if focused == Some(false) && self.visible {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Focus);
                crate::kit::native::activate();
            }
        }
        // focus that went to the app window (or another of ours) leaves the
        // panel open beside it; only leaving the app hides it
        if !super::panel::keep_open() && self.hold_panel.is_none() && self.mode == Mode::Panel && self.visible && self.had_focus && focused == Some(false) && self.screenshot.is_none() && !crate::kit::native::app_active() {
            self.hide(ctx);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.save_widgets(storage);
    }

    fn on_exit(&mut self) {
        crate::kit::cat::quit();
        // tools save some files in the background; let them land
        crate::kit::fs::flush_writes();
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame += 1;
        // screenshots and demo views render egui alone: no native layers
        crate::kit::spin::set_allowed(self.screenshot.is_none() && !self.demo);
        // by time, not by pass count: a still window has few passes, and a
        // theme switch (which brings a pass of its own) must show at once.
        // A pass too soon after the last check asks for one more later
        const THEME_EVERY: std::time::Duration = std::time::Duration::from_millis(250);
        let since = self.theme_checked.map(|t| t.elapsed());
        // the system just said it switched (or we did): look every pass for
        // a moment, as the app's own appearance may follow a beat later
        let noted = THEME_NOTED.with(|n| n.get().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500)));
        if noted {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if !noted && since.is_some_and(|d| d < THEME_EVERY) && self.frame > 3 {
            ctx.request_repaint_after(THEME_EVERY - since.unwrap_or_default());
        } else {
            self.theme_checked = Some(Instant::now());
            sync_theme(&ctx, self.screenshot.is_none());
            let r = if self.mode == Mode::Panel { m::CARD_RADIUS as f64 + 6.0 } else { 16.0 };
            if self.screenshot.is_none() {
                crate::kit::native::apply_glass(r);
            }
        }
        // CMDMEOW_SELF_SHOT=<dir>: open the panel, then let screencapture
        // (run by the app, so with its Screen Recording permission) save the
        // screen, to check how the panel looks over the desktop
        if let Some(dir) = env_once("CMDMEOW_SELF_SHOT") {
            if self.frame == 60 {
                self.open_panel(&ctx);
            }
            if self.frame == 150 {
                let out = std::path::Path::new(&dir).join("panel.png");
                let ok = std::process::Command::new("/usr/sbin/screencapture").arg("-x").arg(&out).status().map(|s| s.success()).unwrap_or(false);
                eprintln!("[self-shot] {} {}", out.display(), if ok { "saved" } else { "failed" });
            }
            ctx.request_repaint();
        }
        if env_once("CMDMEOW_SCALE_LOG").is_some() {
            // the scale egui renders at, logged when it changes (the panel
            // shown on another display)
            let scale = (ctx.pixels_per_point(), ctx.input(|i| i.viewport().native_pixels_per_point));
            if self.debug_scale != Some(scale) {
                self.debug_scale = Some(scale);
                eprintln!("[scale] ppp {} native {:?} frame {}\n{}", scale.0, scale.1, self.frame, crate::kit::native::debug_windows());
            }
        }
        if env_once("CMDMEOW_DEBUG").is_some() {
            match self.frame {
                30 => eprintln!("== start screen {:?}\n{}", ui.max_rect(), crate::kit::native::debug_windows()),
                120 => eprintln!("== panel screen {:?}\n{}", ui.max_rect(), crate::kit::native::debug_windows()),
                150 => {
                    let p = self.page;
                    self.open_window(&ctx, p)
                }
                220 => eprintln!("== app screen {:?}\n{}", ui.max_rect(), crate::kit::native::debug_windows()),
                _ => {}
            }
            ctx.request_repaint();
        }
        let full = ui.max_rect();
        // screenshots: wait until the window has its size for the chosen view
        if self.screenshot.is_some() && (full.size() - self.window_size(&ctx)).length() > 2.0 && self.frame < 60 {
            self.screenshot_step(&ctx);
            return;
        }
        let opaque = self.screenshot.is_some();
        let t = ctx.input(|i| i.time);
        // after a theme switch the hidden panel is painted once in the new
        // theme (TH4): ask for a hidden paint, then build it on that pass
        let paint_hidden = self.mode == Mode::Panel && !self.visible && self.screenshot.is_none() && self.panel_theme.is_some_and(|t| t != glass::theme());
        let mut build_hidden = false;
        if paint_hidden {
            if self.panel_paint_asked {
                self.panel_paint_asked = false;
                build_hidden = true;
            } else {
                self.panel_paint_asked = true;
                ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
                ctx.request_repaint();
            }
        }
        let mut cx = self.cx();
        match self.mode {
            // the root window is the panel; while it's hidden, its pass still
            // runs for the app window and tools' own windows (drawn inside
            // it), but nobody sees the panel: don't build it
            Mode::Panel if !self.visible && self.screenshot.is_none() && !build_hidden => {}
            Mode::Panel => {
                self.panel_theme = Some(glass::theme());
                glass::backdrop_panel(ui.painter(), full, m::CARD_RADIUS + 2.0, opaque);
                let panel = Rect::from_min_size(Pos2::new(full.right() - m::PANEL_WIDTH, full.top()), Vec2::new(m::PANEL_WIDTH, full.height()));
                let before = self.widgets.clone();
                super::panel::panel(self, ui, panel, &mut cx);
                if self.widgets != before {
                    if let Some(s) = frame.storage_mut() {
                        self.save_widgets(s);
                    }
                    self.reshape(&ctx);
                }
            }
            Mode::FdaHelp => {
                let now = ctx.input(|i| i.time);
                super::onboard::help_card(ui, full, now + 0.9, crate::kit::perms::Perm::FullDisk);
            }
            Mode::Setup => {
                glass::backdrop(ui.painter(), full, 14.0, opaque, t);
                super::onboard::setup_ui(self, ui, full);
            }
            Mode::Window => {
                glass::backdrop(ui.painter(), full, 14.0, opaque, t);
                let before = (self.widgets.clone(), self.tools_off.clone());
                super::window::window_ui(self, ui, full, opaque, &mut cx);
                if (&self.widgets, &self.tools_off) != (&before.0, &before.1) {
                    if let Some(s) = frame.storage_mut() {
                        self.save_widgets(s);
                    }
                }
            }
        }
        for i in 0..self.tools.len() {
            if self.tool_on(i) {
                let t = &mut self.tools[i];
                let _ = super::tool::guard(t.id(), || t.windows(&ctx, &mut cx));
            }
        }
        // the notch island (Where CmdMeow lives: Notch or Both)
        if self.screenshot.is_none() {
            super::notch::ui(self, &ctx, &mut cx);
        }
        self.run_actions(&ctx, &mut cx);
        self.draw_toast(ui, full);
        let off_before = (self.tools_off.clone(), crate::kit::sound::on(), super::panel::keep_open(), glass::theme_choice(), crate::kit::native::show_in_dock(), crate::kit::native::show_in_menu_bar(), super::place::get());
        if self.app_open {
            self.app_viewport(&ctx);
        } else if self.visible && self.mode == Mode::Panel && self.screenshot.is_none() {
            self.prewarm_app(&ctx);
        }
        if self.screenshot.is_none() {
            super::onboard::perm_helper(self, &ctx);
        }
        if (&self.tools_off, crate::kit::sound::on(), super::panel::keep_open(), glass::theme_choice(), crate::kit::native::show_in_dock(), crate::kit::native::show_in_menu_bar(), super::place::get()) != (&off_before.0, off_before.1, off_before.2, off_before.3, off_before.4, off_before.5, off_before.6) {
            if let Some(s) = frame.storage_mut() {
                self.save_widgets(s);
            }
        }
        // keep clocks and live numbers moving, once a second on the wall
        // clock's beat (background work asks for its own frames when its
        // numbers change); with nothing on screen the hidden heartbeat above
        // is the only wake-up (a shorter one here would win, since egui keeps
        // the earliest)
        if self.visible {
            ctx.request_repaint_after(glass::next_second());
        } else if self.app_open || self.setup.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(2000));
        }
        self.screenshot_step(&ctx);
        crate::kit::modal::guard_popups(&ctx);
        crate::kit::spin::flush(&ctx);
        crate::kit::welcome_ca::end_pass(&ctx);
        crate::kit::spin::drop_unflushed();
        crate::kit::viewport::end_pass();
        crate::kit::repaint_log::end();
    }
}

/// A debugging switch from the environment, read once: `getenv` locks, and
/// the pass runs up to the display's rate.
fn env_once(key: &'static str) -> Option<&'static std::ffi::OsStr> {
    static VARS: std::sync::Mutex<Vec<(&'static str, Option<&'static std::ffi::OsStr>)>> = std::sync::Mutex::new(Vec::new());
    let mut v = VARS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, val)) = v.iter().find(|(k, _)| *k == key) {
        return *val;
    }
    let val: Option<&'static std::ffi::OsStr> = std::env::var_os(key).map(|s| &*Box::leak(s.into_boxed_os_str()));
    v.push((key, val));
    val
}

/// macOS: right after launch the app window kept showing its first frames
/// (setup frozen on Welcome, clicks working underneath) until it was resized
/// once; from then on it drew fine. So resize it by a point and back once,
/// shortly after it first shows.
static FIRST_FRAMES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The app window is past its first frames (see [`kick_first_frames`]):
/// what it draws now is what the person sees.
pub fn first_frames_shown() -> bool {
    // the kick needs the window's size; without one, give up waiting after 1.5 s
    static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    FIRST_FRAMES.load(std::sync::atomic::Ordering::Relaxed) >= 2 || SINCE.get_or_init(std::time::Instant::now).elapsed().as_secs_f32() > 1.5
}

fn kick_first_frames(ctx: &egui::Context) {
    use std::sync::atomic::Ordering;
    let state = &FIRST_FRAMES;
    let Some(r) = ctx.input(|i| i.viewport().inner_rect) else { return };
    let id = egui::Id::new("kick-first-frames");
    let now = ctx.input(|i| i.time);
    let first = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || now));
    let t = now - first;
    match state.load(Ordering::Relaxed) {
        0 if t > 0.5 => {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(r.size() + egui::vec2(1.0, 0.0)));
            state.store(1, Ordering::Relaxed);
        }
        1 if t > 0.6 => {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(r.size() - egui::vec2(1.0, 0.0)));
            state.store(2, Ordering::Relaxed);
        }
        0 | 1 => ctx.request_repaint(),
        _ => {}
    }
}

/// CMDMEOW_SHOT_ZOOM=<1.1|1.2>: screenshots at that zoom (kit::zoom).
fn shot_zoom() -> Option<f32> {
    std::env::var("CMDMEOW_SHOT_ZOOM").ok().and_then(|v| v.parse().ok())
}

/// The app window's shortest, in points.
const APP_MIN_HEIGHT: f32 = 640.0;

/// `r` with its corners times `k` (native points ↔ a zoomed window's points).
fn scale_rect(r: Rect, k: f32) -> Rect {
    Rect::from_min_max((r.min.to_vec2() * k).to_pos2(), (r.max.to_vec2() * k).to_pos2())
}

pub static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl App {
    pub fn quit(&mut self, ctx: &egui::Context) {
        if crate::kit::fs::is_dev() {
            eprintln!("[window] quit");
        }
        QUIT.store(true, std::sync::atomic::Ordering::SeqCst);
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Close);
    }

    /// The narrowest the app window goes (Settings › Widgets sets it).
    fn min_app_width() -> f32 {
        crate::kit::glass::SIDEBAR_W + super::editor::MIN_WIDTH
    }

    /// The full app in its own native window (traffic lights, resizable).
    fn app_builder() -> egui::ViewportBuilder {
        egui::ViewportBuilder::default()
            .with_title("Cmd+Meow")
            .with_inner_size([m::APP_WIDTH, m::APP_HEIGHT])
            // Settings › Widgets sets the narrowest the window can go
            .with_min_inner_size([Self::min_app_width(), APP_MIN_HEIGHT])
            .with_transparent(true)
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_has_shadow(true)
    }

    /// While the panel is open, keep the app window made but hidden, so a
    /// click on a widget only shows it. Making the native window (and its GPU
    /// surface) on the click was the lag before the window appeared.
    fn prewarm_app(&mut self, ctx: &egui::Context) {
        let id = egui::ViewportId::from_hash_of("cmdmeow-app");
        ctx.show_viewport_deferred(id, Self::app_builder().with_visible(false), |_, _| {});
    }

    fn app_viewport(&mut self, ctx: &egui::Context) {
        let mut builder = Self::app_builder().with_visible(true);
        if self.app_focus {
            builder = builder.with_active(true);
        }
        let id = egui::ViewportId::from_hash_of("cmdmeow-app");
        use super::onboard::Finish;
        let mut finish = Finish::No;
        let mut app_focused = false;
        crate::kit::viewport::show(ctx, id, builder, |ui, _class| {
            self.app_drawn = Some(Instant::now());
            let vctx = ui.ctx().clone();
            if let Some(at) = self.app_asked.take() {
                if crate::kit::fs::is_dev() {
                    eprintln!("[timing] window first frame {} ms after the click", at.elapsed().as_millis());
                }
                // the backdrop and loader mark under the first frames: they
                // show only if the window is still empty after 150 ms (M5)
                self.open_cover = crate::kit::spin::cover(id, ui.max_rect().size(), 16.0).then(OpenCover::new);
            }
            if let Some(cover) = &mut self.open_cover {
                if cover.done(Instant::now()) {
                    crate::kit::spin::uncover(id);
                    self.open_cover = None;
                } else {
                    vctx.request_repaint_after(OpenCover::TICK);
                }
            }
            app_focused = vctx.input(|i| i.viewport().focused) == Some(true);
            // ⌘+ / ⌘− / ⌘0: the shell zooms both windows next pass
            if let Some(ask) = crate::kit::zoom::take_keys(&vctx) {
                self.zoom_ask = Some(ask);
                vctx.request_repaint_of(egui::ViewportId::ROOT);
            }
            if crate::kit::fs::is_dev() {
                // the window leaving the front looks like it closed: say when
                static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if WAS.swap(app_focused, std::sync::atomic::Ordering::Relaxed) != app_focused {
                    let min = vctx.input(|i| i.viewport().minimized);
                    eprintln!("[window] app window {} (minimized {min:?}, panel visible {})", if app_focused { "focused" } else { "lost focus" }, self.visible);
                }
            }
            if self.app_focus {
                self.app_focus = false;
                self.app_focus_until = Some(Instant::now() + APP_FOCUS_GRACE);
                // a minimized window comes back up when it's asked for (a
                // no-op otherwise)
                vctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                vctx.send_viewport_cmd(ViewportCommand::Focus);
                crate::kit::native::activate();
            } else if let Some(until) = self.app_focus_until {
                if app_focused || Instant::now() > until {
                    self.app_focus_until = None;
                } else {
                    vctx.send_viewport_cmd(ViewportCommand::Focus);
                    crate::kit::native::activate();
                    // macOS may refuse to activate an app it didn't see
                    // the user ask for (setup on first launch): the window
                    // still comes to the front instead of opening behind
                    crate::kit::native::bring_app_window_front();
                    vctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
            }
            if vctx.input(|i| i.viewport().close_requested()) {
                if crate::kit::fs::is_dev() {
                    eprintln!("[window] app window closed (close requested; focused {app_focused}, setup {})", self.setup.is_some());
                }
                // closing during setup only hides it: the menu bar brings it back
                super::onboard::stop_key_rec(self);
                self.app_open = false;
                if self.open_cover.take().is_some() {
                    crate::kit::spin::uncover(id);
                }
                crate::kit::spin::remove_underlay(id);
                // the Dock icon goes a moment later: dropping it while macOS
                // still flashes the menu title (⌘W) left "Window" highlighted
                self.dock_off_at = Some(Instant::now());
                return;
            }
            crate::kit::native::apply_glass(16.0);
            kick_first_frames(&vctx);
            let full = ui.max_rect();
            // the same backdrop under egui's surface: an empty frame never
            // shows the blur behind the window
            crate::kit::spin::underlay(id, full.size(), 16.0);
            let t = vctx.input(|i| i.time);
            glass::backdrop(ui.painter(), full, 16.0, false, t);
            if self.setup.is_some() {
                finish = super::onboard::setup_ui(self, ui, full);
                crate::kit::welcome_ca::end_pass(&vctx);
                return;
            }
            crate::kit::welcome_ca::end_pass(&vctx);
            let mut cx = self.cx();
            super::window::window_ui(self, ui, full, false, &mut cx);
            self.draw_toast(ui, full);
            self.run_actions(&vctx, &mut cx);
            vctx.request_repaint_after(glass::next_second());
        });
        if let Some(at) = self.panel_hide_after_open {
            if !self.visible || self.mode != Mode::Panel {
                self.panel_hide_after_open = None;
            } else if app_focused || at.elapsed() > APP_FOCUS_GRACE {
                self.panel_hide_after_open = None;
                self.hide(ctx);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
        if finish != Finish::No {
            crate::kit::login::default_on();
            super::onboard::mark_done();
            super::onboard::stop_key_rec(self);
            self.setup = None;
            self.app_open = false;
            crate::kit::native::set_dock_icon(false);
            match finish {
                Finish::Restart => {
                    crate::kit::perms::relaunch_to_panel();
                    self.quit(ctx);
                }
                Finish::Panel => {
                    self.hold_panel = Some(Instant::now());
                    self.open_panel(ctx);
                }
                Finish::No => {}
            }
        }
    }

    /// Show unfinished setup in the app window, on the step it was left at.
    pub fn open_setup_window(&mut self, ctx: &egui::Context) {
        if self.setup.is_none() {
            self.setup = Some(super::onboard::Setup::new(super::onboard::saved_step()));
        }
        self.ask_app_window();
        crate::kit::native::set_dock_icon(true);
        if self.visible {
            self.panel_hide_after_open = Some(Instant::now());
            ctx.request_repaint();
        }
    }

    /// Open first-run setup again (Settings › General).
    pub fn open_setup(&mut self) {
        super::onboard::stop_key_rec(self);
        self.setup = Some(super::onboard::Setup::new(0));
        self.app_open = true;
        self.app_focus = true;
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        ctx.request_repaint();
        if self.frame == 120 {
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                save_png(&img, &path);
                std::process::exit(0);
            })));
        }
        if self.frame > 400 {
            eprintln!("screenshot was not delivered");
            std::process::exit(1);
        }
    }
}

// ---------------------------------------------------------------- helpers

fn save_png(img: &egui::ColorImage, path: &std::path::Path) {
    let [w, h] = img.size;
    let bg = [18u8, 10, 40];
    let mut buf = image::RgbaImage::new(w as u32, h as u32);
    for (i, px) in img.pixels.iter().enumerate() {
        let [r, g, b, a] = px.to_srgba_unmultiplied();
        let af = a as f32 / 255.0;
        let mix = |c: u8, k: u8| (c as f32 * af + k as f32 * (1.0 - af)).round() as u8;
        buf.put_pixel((i % w) as u32, (i / w) as u32, image::Rgba([mix(r, bg[0]), mix(g, bg[1]), mix(b, bg[2]), 255]));
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = buf.save(path) {
        eprintln!("couldn't save screenshot: {e}");
    }
}

/// The menu bar icon: the Cmd+Meow keycap cat with ⌘ cut out, drawn from
/// vector paths at 36 px (18 pt @2x) and set as a template so macOS tints it.
/// The panel's tallest height on a display whose usable part is `screen`.
fn max_panel_height(screen: Rect) -> f32 {
    (screen.height() - 16.0).max(300.0)
}

/// The panel's top-left corner: under the menu bar icon at `anchor` (its
/// bottom centre), inside `screen`, the usable part of the icon's display.
fn panel_place(anchor: Option<Pos2>, screen: Rect, size: Vec2) -> Pos2 {
    let anchor = anchor.unwrap_or(Pos2::new(screen.max.x - m::PANEL_WIDTH / 2.0 - 16.0, screen.min.y));
    // right edge under the icon's right half, 8 pt from the display's edges
    let right = (anchor.x + m::PANEL_WIDTH / 2.0).min(screen.max.x - 8.0).max(screen.min.x + 8.0 + size.x);
    let x = (right - size.x).max(screen.min.x + 8.0);
    let y = (anchor.y + 6.0).max(screen.min.y).min((screen.max.y - 8.0 - size.y).max(screen.min.y));
    Pos2::new(x, y)
}

fn tray_image() -> tray_icon::Icon {
    let n = 36;
    tray_icon::Icon::from_rgba(crate::kit::brand::glyph_rgba(n), n, n).expect("tray icon")
}

/// Draw the theme picked in Settings › Theme (Auto follows the system's
/// appearance; `CMDMEOW_THEME=light|dark|miami` overrides it for
/// screenshots). On a change: new palette, font weights, egui visuals and
/// window material.
fn sync_theme(ctx: &egui::Context, live: bool) {
    let theme = match std::env::var("CMDMEOW_THEME").as_deref() {
        Ok("light") => glass::Theme::Light,
        Ok("dark") => glass::Theme::Dark,
        Ok("miami") => glass::Theme::Miami,
        _ => glass::theme_choice().resolve(live && crate::kit::native::system_light()),
    };
    let light = theme == glass::Theme::Light;
    if live {
        // once per change (it remembers the last one), and on the first pass
        crate::kit::native::set_dock_theme(theme);
    }
    if glass::set_theme(theme) {
        install_fonts(ctx);
        if live {
            crate::kit::native::set_appearance(light);
        }
        // the new fonts take over mid-pass, so a window may show one frame
        // drawn half with the old ones: paint every window anew for a moment
        eframe::paint_everything_for(std::time::Duration::from_millis(600));
        note_theme();
        ctx.request_repaint();
    }
}

thread_local! {
    /// When the system last said it switched between light and dark.
    static THEME_NOTED: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

fn note_theme() {
    THEME_NOTED.with(|n| n.set(Some(Instant::now())));
}

fn install_fonts(ctx: &egui::Context) {
    use egui::epaint::text::VariationCoords;
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    // read once and shared by every weight (and every theme switch, which
    // installs the fonts again): SF is one big variable font file, and a
    // copy per weight held it in memory three times
    fn system_font(path: &str, cell: &'static std::sync::OnceLock<Option<egui::epaint::text::Blob>>) -> Option<egui::epaint::text::Blob> {
        cell.get_or_init(|| std::fs::read(path).ok().map(|b| Arc::new(b) as egui::epaint::text::Blob)).clone()
    }
    static SF: std::sync::OnceLock<Option<egui::epaint::text::Blob>> = std::sync::OnceLock::new();
    static MONO: std::sync::OnceLock<Option<egui::epaint::text::Blob>> = std::sync::OnceLock::new();
    let sf = system_font("/System/Library/Fonts/SFNS.ttf", &SF);
    let mono = system_font("/System/Library/Fonts/SFNSMono.ttf", &MONO);
    let mut bold_family = vec![];
    let mut hero_family = vec![];
    if let Some(bytes) = sf {
        // light text on dark reads heavier than dark text on light, so light
        // mode sets every weight a step up
        let light = glass::is_light();
        let (w_regular, w_bold, w_hero) = if light { (510.0, 680.0, 680.0) } else { (430.0, 620.0, 620.0) };
        let mut regular = FontData::from_blob(bytes.clone(), 0);
        regular.tweak.coords = VariationCoords::new([("wght", w_regular)]);
        let mut semibold = FontData::from_blob(bytes.clone(), 0);
        semibold.tweak.coords = VariationCoords::new([("wght", w_bold)]);
        let mut hero = FontData::from_blob(bytes, 0);
        hero.tweak.coords = VariationCoords::new([("wght", w_hero)]);
        fonts.font_data.insert("sf".into(), Arc::new(regular));
        fonts.font_data.insert("sf-bold".into(), Arc::new(semibold));
        fonts.font_data.insert("sf-hero".into(), Arc::new(hero));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "sf".into());
        bold_family.push("sf-bold".to_string());
        hero_family.push("sf-hero".to_string());
    }
    if let Some(bytes) = mono {
        fonts.font_data.insert("sf-mono".into(), Arc::new(FontData::from_blob(bytes, 0)));
        fonts.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "sf-mono".into());
    }
    let mut fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    // without SF the hero family is the bold one
    if hero_family.is_empty() {
        hero_family = bold_family.clone();
    }
    hero_family.extend(fallback.iter().cloned());
    bold_family.append(&mut fallback);
    fonts.families.insert(FontFamily::Name("bold".into()), bold_family);
    fonts.families.insert(FontFamily::Name("hero".into()), hero_family);
    ctx.set_fonts(fonts);
    // one look for every window: egui otherwise picks its dark or light style
    // per window from that window's own appearance (ours are pinned, and
    // switch one by one), and the two styles render text differently. A
    // window on the other style made egui rebuild the shared glyph atlas
    // under the other, which then drew garbled text
    let (theme, visuals) = if glass::is_light() { (egui::Theme::Light, egui::Visuals::light()) } else { (egui::Theme::Dark, egui::Visuals::dark()) };
    ctx.set_theme(theme);
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);
    ctx.all_styles_mut(|s| {
        s.visuals.panel_fill = Color32::TRANSPARENT;
        s.visuals.window_fill = glass::BG();
        // menus and tips float with the one shared shadow
        s.visuals.window_shadow = glass::float_shadow_egui();
        s.visuals.popup_shadow = glass::float_shadow_egui();
        s.visuals.window_stroke = egui::Stroke::new(1.0, glass::POPOVER_EDGE());
        // one scroll bar everywhere: slim, floating, in a gutter the content
        // leaves free, so even hovered it never sits on a row or button
        s.spacing.scroll.bar_width = glass::sp::SCROLL_BAR_W;
        s.spacing.scroll.floating = true;
        s.spacing.scroll.floating_allocated_width = glass::sp::SCROLL_GUTTER;
        s.spacing.scroll.bar_outer_margin = (glass::sp::SCROLL_GUTTER - glass::sp::SCROLL_BAR_W) / 2.0;
        s.visuals.widgets.noninteractive.fg_stroke.color = TEXT();
    });
}

/// A toast from a worker thread, shown on the next frame.
fn later_toast(ctx: &egui::Context, msg: &str) {
    crate::kit::toast::say(msg);
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::{link_matches, max_panel_height, m, open_link, panel_place, OpenCover};
    use egui::{Pos2, Rect, Vec2};
    use std::time::Duration;

    /// Passes every `step` ms from the cover's start, with the main thread
    /// held for `stall` ms after the pass at `stall_at` ms; when it goes.
    fn cover_goes_at(step: u64, stall_at: Option<(u64, u64)>) -> u64 {
        let mut c = OpenCover::new();
        let t0 = c.made;
        let mut t = 0;
        loop {
            t += step;
            if let Some((at, len)) = stall_at {
                if t > at && t <= at + step {
                    t += len;
                }
            }
            if c.done(t0 + Duration::from_millis(t)) {
                return t;
            }
            assert!(t < 10_000);
        }
    }

    #[test]
    fn the_open_cover_stays_until_frames_come_steadily() {
        // a window that draws right away: gone at the least time
        let quick = cover_goes_at(16, None);
        assert!((600..700).contains(&quick), "{quick}");
        // a paint that held the main thread for a second: stays until
        // passes ran calm for a while after it
        let stalled = cover_goes_at(16, Some((30, 1000)));
        assert!(stalled >= 1030 + 300 && stalled < 1500, "{stalled}");
        // never longer than the most
        let mut c = OpenCover::new();
        let t0 = c.made;
        let goes = (1..).map(|k| k * 400).find(|t| c.done(t0 + Duration::from_millis(*t))).unwrap();
        assert!(goes >= 4000 && goes < 4400, "{goes}");
    }

    #[test]
    fn open_links_name_a_tool_and_a_route() {
        assert_eq!(open_link("disk-map"), Some(("disk-map".into(), "".into())));
        assert_eq!(open_link("capture/history"), Some(("capture".into(), "history".into())));
        assert_eq!(open_link(""), None);
    }

    #[test]
    fn tools_match_by_id_or_name() {
        assert!(link_matches("lens", "Disk Map", "disk-map"));
        assert!(link_matches("lens", "Disk Map", "lens"));
        assert!(link_matches("keep_awake", "Keep Awake", "keep-awake"));
        assert!(link_matches("keep_awake", "Keep Awake", "keep_awake"));
        assert!(link_matches("claude", "AI Usage", "ai-usage"));
        assert!(!link_matches("lens", "Disk Map", "disk"));
    }

    #[test]
    fn panel_stays_on_the_icons_display() {
        let w = m::PANEL_WIDTH;
        // built-in 1728x1117, menu bar 37 pt
        let built_in = Rect::from_min_max(Pos2::new(0.0, 37.0), Pos2::new(1728.0, 1117.0));
        let h = max_panel_height(built_in);
        assert!(h <= built_in.height());
        let p = panel_place(Some(Pos2::new(1500.0, 37.0)), built_in, Vec2::new(w, h));
        assert!(p.x >= 8.0 && p.x + w <= 1720.0 && p.y >= 37.0 && p.y + h <= 1117.0);
        // icon at the far right: pulled in
        let p = panel_place(Some(Pos2::new(1720.0, 37.0)), built_in, Vec2::new(w, 400.0));
        assert_eq!(p.x + w, 1720.0);
        // a display left of the main one (negative x) keeps the panel there
        let left = Rect::from_min_max(Pos2::new(-1920.0, 25.0), Pos2::new(0.0, 1080.0));
        let p = panel_place(Some(Pos2::new(-200.0, 25.0)), left, Vec2::new(w, 500.0));
        assert!(p.x >= -1912.0 && p.x + w <= -8.0, "{p:?}");
        // a display above the main one (negative y)
        let above = Rect::from_min_max(Pos2::new(0.0, -1055.0), Pos2::new(1920.0, 0.0));
        let p = panel_place(Some(Pos2::new(1800.0, -1055.0)), above, Vec2::new(w, max_panel_height(above)));
        assert!(p.y >= -1055.0 && p.y + max_panel_height(above) <= 0.0, "{p:?}");
        // a stale anchor from another display: still lands on this one
        let p = panel_place(Some(Pos2::new(3000.0, 2000.0)), built_in, Vec2::new(w, 400.0));
        assert!(built_in.contains(p) && p.y + 400.0 <= 1117.0, "{p:?}");
    }
}
