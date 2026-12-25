//! Custom glass Start flyout state, app discovery, 4x4 grid layout,
//! searching (see `startsearch`), keyboard navigation, draggable scrollbar,
//! smooth VSync animations, Settings shortcut, and power actions.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::{Mutex, OnceLock};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

use crate::config::{Rgba, Theme};
use crate::layout::RectF;
use crate::i18n::{tr, trf};
use crate::ui::glide::{Frames, Glide};
use crate::ui::painter::{Align, Painter, TextStyle};

use super::appmenu::AppMenu;
use super::startsearch::{self, Finder};
use super::{icons, pins};

pub const WIDTH: f32 = 480.0;

pub const PAD: f32 = 18.0;
pub const SEARCH_H: f32 = 38.0;
pub const HEADER_H: f32 = 24.0;
pub const FOOTER_H: f32 = 36.0;
pub const GAP_Y: f32 = 12.0;

pub const COLS: usize = 4;
pub const ROWS: usize = 4;
pub const PAGE_SIZE: usize = COLS * ROWS;
/// An app's icon, and how high its row is: room for a name on two lines.
pub const ICON: f32 = 38.0;
const ROW_H: f32 = 91.0;
const ICON_TOP: f32 = 8.0;
const LABEL_GAP: f32 = 5.0;
const LABEL_LINES_H: f32 = 32.0;
const GRID_Y: f32 = PAD + SEARCH_H + GAP_Y + HEADER_H + 8.0;
/// Between the grid and the line under it, and from there to the footer.
const LINE_GAP: f32 = 10.0;
/// Exactly the rows it shows: no sliver of the next one at rest.
pub const HEIGHT: f32 = GRID_Y + ROWS as f32 * ROW_H + 2.0 * LINE_GAP + FOOTER_H + PAD;
/// Tiles fade over this much at the grid's top and bottom while they scroll.
const EDGE_FADE: f32 = 18.0;

pub const WM_START_TICK: u32 = 0x804D; // WM_APP + 77

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Idle caret-only redraw interval (~18 Hz, within the 15-20 Hz target).
const QUERY_MOST: usize = 120;
const CARET_IDLE_INTERVAL: Duration = Duration::from_millis(55);

/// How many icons are put on the graphics card, or asked for ahead, per frame.
pub const ICONS_A_FRAME: usize = 4;

pub fn open_settings() {
    spawn_hidden("explorer.exe", &["ms-settings:"]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartTab {
    Pinned,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
}

impl PowerAction {
    pub const ALL: [PowerAction; 5] = [
        PowerAction::Lock,
        PowerAction::Sleep,
        PowerAction::SignOut,
        PowerAction::Restart,
        PowerAction::ShutDown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PowerAction::Lock => tr("Lock"),
            PowerAction::Sleep => tr("Sleep"),
            PowerAction::SignOut => tr("Sign out"),
            PowerAction::Restart => tr("Restart"),
            PowerAction::ShutDown => tr("Shut down"),
        }
    }

    pub fn glyph(self) -> char {
        match self {
            PowerAction::Lock => '\u{E72E}',
            PowerAction::Sleep => '\u{E708}',
            PowerAction::SignOut => '\u{F3B1}',
            PowerAction::Restart => '\u{E777}',
            PowerAction::ShutDown => '\u{E7E8}',
        }
    }

    pub fn needs_confirm(self) -> bool {
        matches!(self, PowerAction::Restart | PowerAction::ShutDown)
    }

    pub fn run(self) {
        match self {
            PowerAction::Lock => spawn_hidden("rundll32.exe", &["user32.dll,LockWorkStation"]),
            PowerAction::Sleep => spawn_hidden("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]),
            PowerAction::SignOut => spawn_hidden("shutdown.exe", &["/l"]),
            PowerAction::Restart => spawn_hidden("shutdown.exe", &["/r", "/t", "0"]),
            PowerAction::ShutDown => spawn_hidden("shutdown.exe", &["/s", "/t", "0"]),
        }
    }
}

fn spawn_hidden(exe: &str, args: &[&str]) {
    let _ = Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[derive(Clone, Debug)]
pub struct StartApp {
    pub name: String,
    pub target: String,
    pub key: String,
    /// A tool of Windows' or of a developer's kit: found by typing, but not
    /// in the list between the apps.
    pub tool: bool,
}

impl StartApp {
    pub fn launch(&self) {
        launch(&self.target);
    }
}

/// Opens a pin's entry on a thread of its own.
pub fn launch(entry: &str) {
    let target = entry.to_string();
    let spawned = std::thread::Builder::new().name("start-launch".into()).spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};

        struct StaGuard(bool);
        impl Drop for StaGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe {
                        CoUninitialize();
                    }
                }
            }
        }

        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let _com = StaGuard(hr.is_ok());
        let _ = pins::launch(&target);
    });
    if let Err(e) = spawned {
        crate::log::debug(&format!("taskbar: failed to spawn launch thread: {e}"));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartHit {
    Search,
    ClearSearch,
    ToggleTab,
    App(usize),
    Scrollbar,
    Settings,
    Power(PowerAction),
    /// Something in what was found.
    Find(startsearch::Hit),
    /// A line of the open right-click menu; None: beside its lines.
    Menu(Option<usize>),
    /// Anywhere else while that is open.
    MenuAway,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverZone {
    Grid,
    Header,
    Footer,
}

impl StartHit {
    fn zone(self) -> Option<HoverZone> {
        match self {
            StartHit::App(_) => Some(HoverZone::Grid),
            StartHit::ToggleTab | StartHit::ClearSearch => Some(HoverZone::Header),
            StartHit::Settings | StartHit::Power(_) => Some(HoverZone::Footer),
            StartHit::Search | StartHit::Scrollbar | StartHit::Find(_) | StartHit::Menu(_) | StartHit::MenuAway => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartLayout {
    pub search: RectF,
    pub clear: Option<RectF>,
    pub header: RectF,
    pub toggle: RectF,
    pub grid: RectF,
    pub tiles: Vec<(usize, RectF)>,
    pub scroll_track: Option<RectF>,
    pub scroll_thumb: Option<RectF>,
    pub divider: RectF,
    pub settings: RectF,
    pub power: [(PowerAction, RectF); 5],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct LayoutKey {
    searching: bool,
    finding: bool,
    visible_count: usize,
    scroll_pos_bits: u32,
    pinned_empty: bool,
    tab: StartTab,
}

pub struct StartState {
    pub tab: StartTab,
    pub query: String,
    /// Finds more than apps; None in tests of the grid alone.
    pub finder: Option<Finder>,
    /// The right-click menu, while it is open.
    pub menu: Option<AppMenu>,
    /// Opened by the dock's search button: no grid, not even before typing.
    pub search_first: bool,
    /// Where the filters were drawn.
    chips: Vec<(startsearch::Filter, RectF)>,
    pub pinned: Vec<StartApp>,
    pub all: Vec<StartApp>,
    filtered: Vec<StartApp>,
    warm_idx: usize,
    /// Which of the scan's results `all` was made from.
    apps_version: u64,
    /// Reads the icons; ends with the menu.
    pub icons: icons::IconLoader,
    /// Where the grid is scrolled to (DIP), on the island's own spring.
    scroll: Glide,
    /// The display's beat; ends with the menu.
    frames: Option<Frames>,
    /// Where the pointer is, for what is under it once scrolling ends.
    pointer: Option<(f32, f32)>,
    was_gliding: bool,
    /// The names as laid out: that is done once each, not every frame.
    labels: HashMap<String, IDWriteTextLayout>,
    pub selected: usize,
    pub show_selection: bool,
    pub confirm_power: Option<PowerAction>,

    // Animation state
    last_tick: Instant,
    last_dt: f32,
    grid_anim_at: Option<Instant>,
    grid_anim_done: bool,
    caret_reset_at: Instant,
    last_caret_draw: Instant,
    confirm_at: Instant,
    dirty: bool,

    dragging_scroll: bool,
    scroll_hover: f32,

    search_focused: bool,
    search_focus_anim: f32,
    search_pulse: f32,
    search_pulse_x: f32,
    clear_anim: f32,
    caret_x: f32,
    caret_target_x: f32,
    caret_init: bool,

    hover_hit: Option<StartHit>,
    hover_zone: Option<HoverZone>,
    hover_rect: Option<RectF>,
    hover_alpha: f32,
    tile_boosts: HashMap<usize, f32>,

    sel_rect: Option<RectF>,
    sel_alpha: f32,

    pressed: Option<StartHit>,
    press_depth: f32,

    layout_cache: Option<(LayoutKey, StartLayout)>,
    #[cfg(test)]
    layout_computes: usize,
}

impl StartState {
    /// `search_first`: for searching, by the dock's search button.
    pub fn new(pins_cfg: &[String], search_first: bool) -> Self {
        let pinned = load_pinned(pins_cfg);
        start_scan();
        let (found, apps_version) = found_apps();
        let all = merged(&pinned, &found);
        let tab = if pinned.is_empty() { StartTab::All } else { StartTab::Pinned };
        let now = Instant::now();
        let mut state = Self {
            tab,
            query: String::new(),
            finder: Some(Finder::new()),
            menu: None,
            search_first,
            chips: Vec::new(),
            pinned,
            all,
            filtered: Vec::new(),
            warm_idx: 0,
            apps_version,
            icons: icons::IconLoader::default(),
            scroll: Glide::default(),
            frames: None,
            pointer: None,
            was_gliding: false,
            labels: HashMap::new(),
            selected: 0,
            show_selection: false,
            confirm_power: None,
            last_tick: now,
            last_dt: 1.0 / 60.0,
            grid_anim_at: None,
            grid_anim_done: false,
            caret_reset_at: now,
            last_caret_draw: now,
            confirm_at: now,
            dirty: true,
            dragging_scroll: false,
            scroll_hover: 0.0,
            search_focused: true,
            search_focus_anim: 0.0,
            search_pulse: 0.0,
            search_pulse_x: WIDTH * 0.5,
            clear_anim: 0.0,
            caret_x: PAD + 34.0,
            caret_target_x: PAD + 34.0,
            caret_init: false,
            hover_hit: None,
            hover_zone: None,
            hover_rect: None,
            hover_alpha: 0.0,
            tile_boosts: HashMap::new(),
            sel_rect: None,
            sel_alpha: 0.0,
            pressed: None,
            press_depth: 0.0,
            layout_cache: None,
            #[cfg(test)]
            layout_computes: 0,
        };
        state.rebuild_filtered();
        state
    }

    pub fn is_scrolling(&self) -> bool {
        self.dragging_scroll || self.scroll.moving()
    }

    /// Moving too fast for a highlight to follow: it would hop from tile to
    /// tile under a pointer that stands still.
    fn is_gliding(&self) -> bool {
        !self.dragging_scroll && (self.scroll.remaining() > 3.0 || self.scroll.speed().abs() > 60.0)
    }

    /// Ticks window `hwnd` once per frame, never faster than it can draw.
    pub fn start_frames(&mut self, hwnd: isize) {
        self.frames = Some(Frames::start(hwnd, WM_START_TICK));
    }

    pub fn point_at(&mut self, x: f32, y: f32) {
        self.pointer = Some((x, y));
    }

    pub fn is_entrance_animating(&self) -> bool {
        !self.grid_anim_done
    }

    /// Starts (or restarts) the tile entrance animation clock when the flyout
    /// becomes visible.
    pub fn start_entrance(&mut self) {
        self.start_entrance_at(Instant::now());
    }

    fn start_entrance_at(&mut self, now: Instant) {
        self.grid_anim_at = Some(now);
        self.grid_anim_done = false;
        self.last_tick = now;
        self.dirty = true;
    }

    pub fn is_dragging_scroll(&self) -> bool {
        self.dragging_scroll
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn next_warm_target(&mut self) -> Option<(String, String)> {
        let app = self.all.get(self.warm_idx)?;
        self.warm_idx += 1;
        Some((app.key.clone(), app.target.clone()))
    }

    pub fn tick(&mut self) -> bool {
        // Before the drawing, so the next frame isn't missed while it runs.
        if let Some(f) = &self.frames {
            f.ack();
        }
        self.refresh_apps();
        self.tick_at(Instant::now())
    }

    /// Takes over what the scan has found since the menu opened.
    fn refresh_apps(&mut self) {
        if found_version() != self.apps_version {
            let (found, version) = found_apps();
            self.apps_version = version;
            self.set_found(&found);
        }
    }

    /// The installed apps are `found` now. What is selected stays selected,
    /// wherever it has moved to, so Enter never starts another app.
    fn set_found(&mut self, found: &[StartApp]) {
        let chosen = self.filtered.get(self.selected).map(|a| a.key.clone()).filter(|_| self.show_selection);
        self.all = merged(&self.pinned, found);
        self.warm_idx = 0;
        self.rebuild_filtered();
        self.selected = chosen.and_then(|k| self.filtered.iter().position(|a| a.key == k)).unwrap_or(0);
        self.scroll.limit(self.max_scroll_dip());
        self.labels.clear();
        self.dirty = true;
    }

    /// Whether app `key` has a tile in view.
    pub fn shows(&mut self, key: &str) -> bool {
        let (layout, apps) = self.layout_and_apps();
        if layout.tiles.iter().any(|&(i, _)| apps.get(i).is_some_and(|a| a.key == key)) {
            return true;
        }
        self.finding().is_some_and(|(f, view)| f.icons(view).iter().any(|(_, k, _)| k == key))
    }

    fn tick_at(&mut self, now: Instant) -> bool {
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;
        self.last_dt = dt;

        let mut changed = std::mem::take(&mut self.dirty);
        if let Some(f) = &mut self.finder {
            changed |= f.poll();
        }
        if let Some((f, view)) = self.finding() {
            changed |= f.step(dt, view);
        }

        let k_smooth = exp_lerp(16.0, dt);
        let k_fast = exp_lerp(22.0, dt);
        let k_focus = exp_lerp(12.0, dt);

        if self.scroll.moving() {
            let before = self.scroll.pos();
            if crate::ui::hover::animations_on() {
                self.scroll.step(dt);
            } else {
                self.scroll.jump(self.scroll.target());
            }
            // The highlights belong to the tiles: they move with them at once
            // and only glide from one tile to another.
            let moved = self.scroll.pos() - before;
            for r in [self.hover_rect.as_mut().filter(|_| self.hover_zone == Some(HoverZone::Grid)), self.sel_rect.as_mut()].into_iter().flatten() {
                r.y -= moved;
            }
            self.invalidate_layout();
            changed = true;
        }
        let gliding = self.is_gliding();
        if self.was_gliding && !gliding && let Some((x, y)) = self.pointer {
            // Another tile has come under a pointer that didn't move.
            let under = self.hit(x, y).map(|(h, _)| h);
            self.set_hover(under);
        }
        self.was_gliding = gliding;
        let hover_hit = self.hover_hit.filter(|h| !(gliding && matches!(h, StartHit::App(_))));

        // Scrollbar hover/drag thickness animation
        let sb_target = if self.dragging_scroll || self.hover_hit == Some(StartHit::Scrollbar) { 1.0 } else { 0.0 };
        changed |= step_f32(&mut self.scroll_hover, sb_target, k_fast, 0.002);

        // Search box focus glow, click ripple, clear button fade, and caret glide
        let focus_target = if self.search_focused { 1.0 } else { 0.0 };
        changed |= step_f32(&mut self.search_focus_anim, focus_target, k_focus, 0.002);
        if self.search_pulse > 0.0 {
            self.search_pulse *= (-6.0 * dt).exp();
            if self.search_pulse < 0.005 {
                self.search_pulse = 0.0;
            }
            changed = true;
        }
        let clear_target = if self.is_searching() { 1.0 } else { 0.0 };
        changed |= step_f32(&mut self.clear_anim, clear_target, k_fast, 0.002);
        if self.caret_init {
            changed |= step_f32(&mut self.caret_x, self.caret_target_x, exp_lerp(28.0, dt), 0.1);
        }

        // Press squish
        let press_target = if self.pressed.is_some() { 1.0 } else { 0.0 };
        changed |= step_f32(&mut self.press_depth, press_target, exp_lerp(28.0, dt), 0.002);

        // Gliding hover pill & tile hover lift
        let (hover_target, sel_target, tile_count) = {
            let _ = self.layout();
            let l = self.cached_layout();
            let hover_target = hover_hit.and_then(|h| rect_for_hit(l, h));
            let sel_target = if self.show_selection || self.is_searching() {
                l.tiles.iter().find(|(idx, _)| *idx == self.selected).map(|(_, r)| *r)
            } else {
                None
            };
            (hover_target, sel_target, l.tiles.len())
        };
        if let Some(tr) = hover_target {
            let zone = hover_hit.and_then(StartHit::zone);
            if zone != self.hover_zone || self.hover_rect.is_none() {
                self.hover_zone = zone;
                self.hover_rect = Some(tr);
                changed = true;
            } else if let Some(cur) = self.hover_rect.as_mut() {
                changed |= step_rect(cur, tr, k_fast, 0.05);
            }
            changed |= step_f32(&mut self.hover_alpha, 1.0, k_fast, 0.002);
        } else if self.hover_alpha > 0.0 || self.hover_rect.is_some() || self.hover_zone.is_some() {
            changed |= step_f32(&mut self.hover_alpha, 0.0, k_fast, 0.01);
            if self.hover_alpha == 0.0 {
                self.hover_rect = None;
                self.hover_zone = None;
            }
        }

        // Per-tile smooth hover scale-in and scale-out
        let active_tile = match hover_hit {
            Some(StartHit::App(idx)) => Some(idx),
            _ => None,
        };
        if let Some(idx) = active_tile {
            self.tile_boosts.entry(idx).or_insert(0.0);
        }
        self.tile_boosts.retain(|&idx, v| {
            let target = if Some(idx) == active_tile { 1.0 } else { 0.0 };
            if step_f32(v, target, k_smooth, 0.005) {
                changed = true;
            }
            *v > 0.0 || Some(idx) == active_tile
        });

        // Gliding keyboard selection outline (hidden until arrow key or search is active)
        if let Some(tr) = sel_target {
            match self.sel_rect.as_mut() {
                Some(cur) => {
                    changed |= step_rect(cur, tr, k_fast, 0.05);
                }
                None => {
                    self.sel_rect = Some(tr);
                    changed = true;
                }
            }
            changed |= step_f32(&mut self.sel_alpha, 1.0, k_smooth, 0.002);
        } else if self.sel_alpha > 0.0 || self.sel_rect.is_some() {
            changed |= step_f32(&mut self.sel_alpha, 0.0, k_smooth, 0.01);
            if self.sel_alpha == 0.0 {
                self.sel_rect = None;
            }
        }

        // Grid entrance stagger animation (ensure one final settled frame)
        if !self.grid_anim_done {
            let anim_at = *self.grid_anim_at.get_or_insert(now);
            changed = true;
            let duration = grid_anim_duration(tile_count);
            if now.duration_since(anim_at).as_secs_f32() >= duration {
                self.grid_anim_done = true;
            }
        }

        // Power confirmation button pulse
        if self.confirm_power.is_some() {
            changed = true;
        }

        if changed {
            self.last_caret_draw = now;
            return true;
        }

        // Idle caret breathing animation throttled to ~18 Hz once past initial solid hold
        if self.search_focused
            && self.search_focus_anim > 0.05
            && now.duration_since(self.caret_reset_at).as_secs_f32() >= 0.45
            && now.duration_since(self.last_caret_draw) >= CARET_IDLE_INTERVAL
        {
            self.last_caret_draw = now;
            return true;
        }

        false
    }

    pub fn drag_scroll(&mut self, y: f32) {
        let max = self.max_scroll_dip();
        if max <= 0.0 {
            return;
        }
        let sb = {
            let l = self.layout();
            (l.scroll_track, l.scroll_thumb)
        };
        let (Some(track), Some(thumb)) = sb else {
            return;
        };
        let travel = (track.h - thumb.h).max(1.0);
        let ratio = ((y - track.y - thumb.h * 0.5) / travel).clamp(0.0, 1.0);
        let next = ratio * max;
        if self.scroll.moving() || (next - self.scroll.pos()).abs() > 1e-3 {
            self.scroll.jump(next);
            self.invalidate_layout();
            self.dirty = true;
        }
    }

    pub fn set_hover(&mut self, hit: Option<StartHit>) {
        if let Some(m) = &mut self.menu {
            self.dirty |= m.point_at(if let Some(StartHit::Menu(l)) = hit { l } else { None });
        }
        let next = hit.filter(|h| !matches!(h, StartHit::Search));
        let found = next.and_then(|h| if let StartHit::Find(f) = h { Some(f) } else { None });
        if self.finder.as_mut().is_some_and(|f| f.set_hover(found)) {
            self.dirty = true;
        }
        if next != self.hover_hit {
            self.hover_hit = next;
            self.dirty = true;
        }
    }

    pub fn clear_hover(&mut self) {
        self.pointer = None;
        if !self.dragging_scroll && (self.hover_hit.is_some() || self.pressed.is_some()) {
            self.hover_hit = None;
            self.pressed = None;
            self.dirty = true;
        }
        if let Some(f) = &mut self.finder {
            self.dirty |= f.set_hover(None);
        }
    }

    pub fn set_pressed(&mut self, hit: Option<StartHit>, click_x: f32, click_y: f32) {
        self.pressed = hit;
        self.dirty = true;
        match hit {
            Some(StartHit::Search) => self.click_search(click_x),
            Some(StartHit::Scrollbar) => {
                self.dragging_scroll = true;
                self.drag_scroll(click_y);
            }
            _ => {}
        }
    }

    pub fn release_pressed(&mut self) {
        if self.pressed.is_some() || self.dragging_scroll {
            self.pressed = None;
            self.dragging_scroll = false;
            self.dirty = true;
        }
    }

    pub fn click_search(&mut self, click_x: f32) {
        self.search_focused = true;
        self.search_pulse = 1.0;
        self.search_pulse_x = click_x.clamp(PAD + 8.0, WIDTH - PAD - 8.0);
        self.caret_reset_at = Instant::now();
        self.confirm_power = None;
        self.dirty = true;
    }

    pub fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// What was found shows in the place of the grid.
    pub fn is_finding(&self) -> bool {
        self.finder.is_some() && (self.search_first || self.is_searching())
    }

    /// The finder, while it is what shows, and the room it has.
    pub fn finding(&mut self) -> Option<(&mut Finder, RectF)> {
        if !self.is_finding() {
            return None;
        }
        let grid = self.layout().grid;
        self.finder.as_mut().map(|f| (f, grid))
    }

    fn look(&mut self) {
        self.menu = None;
        if let Some(f) = &mut self.finder {
            f.look(&self.query);
        }
        self.scroll.jump(0.0);
        self.selected = 0;
        self.show_selection = false;
        self.sel_rect = None;
        self.tile_boosts.clear();
        self.hover_hit = None;
        self.caret_reset_at = Instant::now();
        self.confirm_power = None;
        self.dirty = true;
    }

    pub fn heading(&self) -> &'static str {
        match self.tab {
            StartTab::Pinned => tr("Pinned"),
            StartTab::All => tr("All apps"),
        }
    }

    pub fn toggle_label(&self) -> String {
        match self.tab {
            StartTab::Pinned => format!("{} ›", tr("All apps")),
            StartTab::All => format!("‹ {}", tr("Pinned")),
        }
    }

    fn rebuild_filtered(&mut self) {
        self.filtered = match self.tab {
            StartTab::Pinned if !self.pinned.is_empty() => self.pinned.clone(),
            _ => self.all.iter().filter(|a| !a.tool).cloned().collect(),
        };
        self.invalidate_layout();
    }

    pub fn filtered_apps(&self) -> &[StartApp] {
        &self.filtered
    }

    pub fn visible_count(&self) -> usize {
        self.filtered_apps().len()
    }

    pub fn max_scroll(&self) -> usize {
        let total_rows = self.visible_count().div_ceil(COLS);
        total_rows.saturating_sub(ROWS)
    }

    fn max_scroll_dip(&self) -> f32 {
        self.max_scroll() as f32 * ROW_H
    }

    pub fn scroll_by_delta(&mut self, wheel_delta: i16) -> bool {
        if let Some((f, view)) = self.finding() {
            f.wheel(i32::from(wheel_delta), view);
            return true;
        }
        let max = self.max_scroll_dip();
        let next = wheel_target(self.scroll.pos(), self.scroll.target(), wheel_delta).clamp(0.0, max);
        if (next - self.scroll.target()).abs() < 0.01 {
            return false;
        }
        self.scroll.go_to(next, max);
        self.dirty = true;
        true
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        if let Some((f, view)) = self.finding() {
            // A list: up and down go one line, not a row of the grid.
            let by = delta.signum();
            let moved = delta.unsigned_abs() == COLS && f.move_selection(by, view);
            self.dirty |= moved;
            return moved;
        }
        let count = self.visible_count();
        if count == 0 {
            return false;
        }
        if !self.show_selection {
            self.show_selection = true;
            self.selected = 0;
            self.dirty = true;
            return true;
        }
        let next = (self.selected as isize + delta).clamp(0, (count - 1) as isize) as usize;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        let top = (self.selected / COLS) as f32 * ROW_H;
        let page = ROWS as f32 * ROW_H;
        let max = self.max_scroll_dip();
        if top < self.scroll.target() {
            self.scroll.go_to(top, max);
        } else if top + ROW_H > self.scroll.target() + page {
            self.scroll.go_to(top + ROW_H - page, max);
        }
        self.dirty = true;
        true
    }

    pub fn push_char(&mut self, ch: char) -> bool {
        if ch.is_control() || self.query.chars().count() >= QUERY_MOST {
            return false;
        }
        self.query.push(ch);
        self.search_focused = true;
        self.look();
        true
    }

    /// Text from the clipboard, as far as it fits on the line.
    pub fn paste(&mut self, text: &str) -> bool {
        let room = QUERY_MOST.saturating_sub(self.query.chars().count());
        let line = text.lines().next().unwrap_or_default();
        let more: String = line.chars().filter(|c| !c.is_control()).take(room).collect();
        if more.is_empty() {
            return false;
        }
        self.query.push_str(&more);
        self.search_focused = true;
        self.look();
        true
    }

    /// Takes the last word off what is typed.
    pub fn delete_word(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        let kept = self.query.trim_end().trim_end_matches(|c: char| !c.is_whitespace()).len();
        self.query.truncate(kept);
        self.look();
        true
    }

    pub fn backspace(&mut self) -> bool {
        self.confirm_power = None;
        self.search_focused = true;
        self.caret_reset_at = Instant::now();
        if self.query.pop().is_some() {
            self.look();
            true
        } else {
            false
        }
    }

    pub fn clear_query(&mut self) -> bool {
        self.confirm_power = None;
        self.search_focused = true;
        self.caret_reset_at = Instant::now();
        if !self.query.is_empty() {
            self.query.clear();
            self.look();
            self.grid_anim_at = Some(Instant::now());
            self.grid_anim_done = false;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn toggle_tab(&mut self) {
        self.confirm_power = None;
        self.query.clear();
        self.scroll.jump(0.0);
        self.selected = 0;
        self.show_selection = false;
        self.sel_rect = None;
        self.tile_boosts.clear();
        self.grid_anim_at = Some(Instant::now());
        self.grid_anim_done = false;
        self.caret_reset_at = Instant::now();
        self.dirty = true;
        self.tab = match self.tab {
            StartTab::Pinned => StartTab::All,
            StartTab::All => {
                if self.pinned.is_empty() { StartTab::All } else { StartTab::Pinned }
            }
        };
        self.rebuild_filtered();
    }

    /// Returns `true` when the power action was executed (flyout should close).
    pub fn click_power(&mut self, action: PowerAction) -> bool {
        self.dirty = true;
        if action.needs_confirm() && self.confirm_power != Some(action) {
            self.confirm_power = Some(action);
            self.confirm_at = Instant::now();
            return false;
        }
        self.confirm_power = None;
        action.run();
        true
    }

    pub fn app_at(&self, index: usize) -> Option<StartApp> {
        self.filtered.get(index).cloned()
    }

    fn layout_key(&self) -> LayoutKey {
        LayoutKey {
            searching: self.is_searching(),
            finding: self.is_finding(),
            visible_count: self.visible_count(),
            scroll_pos_bits: self.scroll.pos().to_bits(),
            pinned_empty: self.pinned.is_empty(),
            tab: self.tab,
        }
    }

    fn invalidate_layout(&mut self) {
        self.layout_cache = None;
    }

    fn cached_layout(&self) -> &StartLayout {
        &self.layout_cache.as_ref().expect("layout cache populated").1
    }

    pub fn layout(&mut self) -> &StartLayout {
        let key = self.layout_key();
        let needs_rebuild = match &self.layout_cache {
            Some((cached_key, _)) => *cached_key != key,
            None => true,
        };
        if needs_rebuild {
            let computed = self.compute_layout();
            #[cfg(test)]
            {
                self.layout_computes += 1;
            }
            self.layout_cache = Some((key, computed));
        }
        self.cached_layout()
    }

    pub fn layout_and_apps(&mut self) -> (&StartLayout, &[StartApp]) {
        let _ = self.layout();
        (self.cached_layout(), &self.filtered)
    }

    fn compute_layout(&self) -> StartLayout {
        let inner_w = WIDTH - 2.0 * PAD;
        let search = RectF { x: PAD, y: PAD, w: inner_w, h: SEARCH_H };
        let clear = self.is_searching().then_some(RectF {
            x: search.x + search.w - 32.0,
            y: search.y + 5.0,
            w: 26.0,
            h: search.h - 10.0,
        });

        let header_y = search.y + search.h + GAP_Y;
        let header = RectF { x: PAD, y: header_y, w: inner_w, h: HEADER_H };
        let toggle_w = 82.0;
        let toggle = RectF { x: PAD + inner_w - toggle_w, y: header_y, w: toggle_w, h: HEADER_H };

        let footer_y = HEIGHT - PAD - FOOTER_H;
        let divider = RectF { x: PAD, y: footer_y - LINE_GAP, w: inner_w, h: 1.0 };

        // As wide as the search box; the scrollbar has the margin.
        let grid = RectF { x: PAD, y: GRID_Y, w: inner_w, h: ROWS as f32 * ROW_H };

        let cell_w = (grid.w / COLS as f32).floor();
        let cell_h = ROW_H;
        let finding = self.is_finding();
        let total = if finding { 0 } else { self.visible_count() };
        let max_scroll = if finding { 0 } else { self.max_scroll() };
        let scroll_px = self.scroll.pos().clamp(0.0, self.max_scroll_dip());
        let first_row = (scroll_px / cell_h).floor() as usize;
        let start_idx = first_row * COLS;
        let max_slots = (ROWS + 1) * COLS;
        let count = total.saturating_sub(start_idx).min(max_slots);
        let mut tiles = Vec::with_capacity(count);
        for slot in 0..count {
            let idx = start_idx + slot;
            let col = idx % COLS;
            let row = idx / COLS;
            let r = RectF {
                x: grid.x + col as f32 * cell_w + 3.0,
                y: grid.y + row as f32 * cell_h - scroll_px + 3.0,
                w: cell_w - 6.0,
                h: cell_h - 6.0,
            };
            if r.y + r.h > grid.y && r.y < grid.y + grid.h {
                tiles.push((idx, r));
            }
        }

        let (scroll_track, scroll_thumb) = if max_scroll > 0 {
            let track = RectF { x: WIDTH - PAD + 2.0, y: grid.y + 4.0, w: PAD - 4.0, h: (grid.h - 8.0).max(20.0) };
            let total_rows = (total.div_ceil(COLS)).max(ROWS) as f32;
            let thumb_h = (track.h * (ROWS as f32 / total_rows)).max(28.0);
            let travel = (track.h - thumb_h).max(0.0);
            let ratio = (scroll_px / self.max_scroll_dip()).clamp(0.0, 1.0);
            let thumb = RectF { x: track.x, y: track.y + travel * ratio, w: track.w, h: thumb_h };
            (Some(track), Some(thumb))
        } else {
            (None, None)
        };

        // Footer: Settings pill on the left, compact icon-only power buttons on the right
        let settings = RectF { x: PAD, y: footer_y + 2.0, w: 112.0, h: FOOTER_H - 4.0 };
        let btn_s = 32.0;
        let btn_gap = 6.0;
        let power_total_w = btn_s * 5.0 + btn_gap * 4.0;
        // The plate behind them ends where the grid does.
        let power_x0 = PAD + inner_w - power_total_w - 2.0;
        let power = std::array::from_fn(|idx| {
            let action = PowerAction::ALL[idx];
            let r = RectF {
                x: power_x0 + idx as f32 * (btn_s + btn_gap),
                y: footer_y + (FOOTER_H - btn_s) * 0.5,
                w: btn_s,
                h: btn_s,
            };
            (action, r)
        });

        StartLayout { search, clear, header, toggle, grid, tiles, scroll_track, scroll_thumb, divider, settings, power }
    }

    /// Opens the menu of the app or result at this point, in the place of one
    /// that is open. True: draw again.
    pub fn open_menu(&mut self, x: f32, y: f32, pins: &[String]) -> bool {
        let was = self.menu.take().is_some();
        let room = RectF { x: 8.0, y: 8.0, w: WIDTH - 16.0, h: HEIGHT - 16.0 };
        self.menu = match self.hit(x, y).map(|(h, _)| h) {
            Some(StartHit::App(i)) => self.app_at(i).map(|a| AppMenu::of_app(&a.target, &a.name, Some(pins), (x, y), room)),
            Some(StartHit::Find(startsearch::Hit::Item(i) | startsearch::Hit::Act(i, _))) => {
                self.finder.as_ref().and_then(|f| f.found_at(i)).and_then(|f| AppMenu::of_found(&f, Some(pins), (x, y), room))
            }
            _ => None,
        };
        self.dirty = true;
        was || self.menu.is_some()
    }

    pub fn close_menu(&mut self) -> bool {
        let was = self.menu.take().is_some();
        self.dirty |= was;
        was
    }

    /// The pins have changed while the menu shows them.
    pub fn set_pinned(&mut self, list: &[String]) {
        self.pinned = load_pinned(list);
        let (found, version) = found_apps();
        self.apps_version = version;
        self.set_found(&found);
        self.invalidate_layout();
    }

    pub fn hit(&mut self, x: f32, y: f32) -> Option<(StartHit, RectF)> {
        if let Some(m) = &self.menu {
            return Some((m.hit(x, y).map_or(StartHit::MenuAway, StartHit::Menu), RectF::default()));
        }
        let _ = self.layout();
        let l = self.cached_layout();
        if self.is_finding()
            && let Some(h) = self.finder.as_ref().and_then(|f| f.hit(x, y, &self.chips, l.grid))
        {
            return Some((StartHit::Find(h), l.grid));
        }
        if let Some(r) = l.clear && in_rect(r, x, y) {
            return Some((StartHit::ClearSearch, r));
        }
        if !self.is_searching() && !self.is_finding() && !self.pinned.is_empty() && in_rect(l.toggle, x, y) {
            return Some((StartHit::ToggleTab, l.toggle));
        }
        if let Some(track) = l.scroll_track && in_rect(track, x, y) {
            return Some((StartHit::Scrollbar, track));
        }
        if in_rect(l.grid, x, y) {
            for &(idx, r) in &l.tiles {
                if in_rect(r, x, y) {
                    return Some((StartHit::App(idx), r));
                }
            }
        }
        if in_rect(l.settings, x, y) {
            return Some((StartHit::Settings, l.settings));
        }
        for &(action, r) in &l.power {
            if in_rect(r, x, y) {
                return Some((StartHit::Power(action), r));
            }
        }
        if in_rect(l.search, x, y) {
            return Some((StartHit::Search, l.search));
        }
        None
    }
}

fn rect_for_hit(l: &StartLayout, hit: StartHit) -> Option<RectF> {
    match hit {
        StartHit::ClearSearch => l.clear,
        StartHit::ToggleTab => Some(l.toggle),
        StartHit::App(idx) => l.tiles.iter().find(|(i, _)| *i == idx).map(|(_, r)| *r),
        StartHit::Settings => Some(l.settings),
        StartHit::Power(action) => l.power.iter().find(|(a, _)| *a == action).map(|(_, r)| *r),
        StartHit::Search | StartHit::Scrollbar | StartHit::Find(_) | StartHit::Menu(_) | StartHit::MenuAway => None,
    }
}

/// Where a turn of the wheel takes the grid. A notch ends on a whole row, so
/// no row stays cut in half; a wheel that is spun goes two rows a notch. A
/// touchpad's small pieces go exactly as far as they say.
fn wheel_target(pos: f32, target: f32, delta: i16) -> f32 {
    let turn = -f32::from(delta) / 120.0;
    if delta % 120 != 0 {
        // Turning back drops what was still ahead.
        let from = if (target - pos) * turn < 0.0 { pos } else { target };
        return from + turn * ROW_H;
    }
    let row = |v: f32| v / ROW_H;
    let from = match (target - pos) * turn < 0.0 {
        true if turn < 0.0 => row(pos).ceil(),
        true => row(pos).floor(),
        false if turn < 0.0 => row(target).ceil(),
        false => row(target).floor(),
    };
    let step = if (target - pos) * turn > 1.5 * ROW_H * turn.abs() { 2.0 } else { 1.0 };
    (from + turn * step) * ROW_H
}

/// How much of something centred at `y` shows in the grid: it fades at the
/// top and bottom instead of being cut off.
fn edge_alpha(y: f32, grid: RectF) -> f32 {
    ((y - grid.y).min(grid.y + grid.h - y) / EDGE_FADE).clamp(0.0, 1.0)
}

/// When the app at `idx` starts to come in. Only the first page is staggered:
/// what is scrolled to later is simply there.
fn entrance_delay(idx: usize) -> f32 {
    idx.min(PAGE_SIZE - 1) as f32 * 0.012
}

fn in_rect(r: RectF, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

fn exp_lerp(speed: f32, dt: f32) -> f32 {
    1.0 - (-speed * dt).exp()
}

fn lerp(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k.clamp(0.0, 1.0)
}

fn step_f32(cur: &mut f32, target: f32, k: f32, eps: f32) -> bool {
    if (*cur - target).abs() <= eps {
        if *cur != target {
            *cur = target;
            return true;
        }
        return false;
    }
    let next = lerp(*cur, target, k);
    if (next - target).abs() <= eps {
        *cur = target;
    } else {
        *cur = next;
    }
    true
}

fn step_rect(cur: &mut RectF, target: RectF, k: f32, eps: f32) -> bool {
    let x = step_f32(&mut cur.x, target.x, k, eps);
    let y = step_f32(&mut cur.y, target.y, k, eps);
    let w = step_f32(&mut cur.w, target.w, k, eps);
    let h = step_f32(&mut cur.h, target.h, k, eps);
    x || y || w || h
}

fn grid_anim_duration(tile_count: usize) -> f32 {
    if tile_count == 0 {
        0.0
    } else {
        ((tile_count - 1) as f32) * 0.012 + 0.20
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba(c.0, c.1, c.2, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}
/// The installed apps found so far, and how often that changed.
struct Found {
    apps: Vec<StartApp>,
    version: u64,
}

static FOUND: Mutex<Found> = Mutex::new(Found { apps: Vec::new(), version: 0 });

fn found() -> std::sync::MutexGuard<'static, Found> {
    FOUND.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn found_version() -> u64 {
    found().version
}

fn found_apps() -> (Vec<StartApp>, u64) {
    let f = found();
    (f.apps.clone(), f.version)
}

/// Looks for the installed apps, once, on a thread of its own: the shortcuts
/// first, then the Store's apps, which take seconds. An open menu takes over
/// each as it comes (`refresh_apps`).
fn start_scan() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let publish = |apps: &[StartApp]| {
            let mut f = found();
            f.apps = apps.to_vec();
            f.version += 1;
        };
        let spawned = std::thread::Builder::new().name("start-apps".into()).spawn(move || {
            let (mut apps, mut seen) = (Vec::new(), HashSet::new());
            for (var, dir) in [("APPDATA", START_FOLDER), ("PROGRAMDATA", START_FOLDER)] {
                if let Ok(root) = std::env::var(var) {
                    walk_shortcuts(&PathBuf::from(root).join(dir), &mut apps, &mut seen);
                }
            }
            publish(&apps);
            scan_uwp_apps(&mut apps, &mut seen);
            publish(&apps);
        });
        if let Err(e) = spawned {
            crate::log::debug(&format!("start apps thread failed: {e}"));
        }
    });
}

const START_FOLDER: &str = r"Microsoft\Windows\Start Menu\Programs";

/// The pinned apps and those `found`, each name once, by name.
fn merged(pinned: &[StartApp], found: &[StartApp]) -> Vec<StartApp> {
    let mut seen = HashSet::new();
    let mut apps: Vec<StartApp> = pinned.iter().chain(found).filter(|a| seen.insert(a.name.to_ascii_lowercase())).cloned().collect();
    apps.sort_by_cached_key(|a| a.name.to_ascii_lowercase());
    apps
}

/// The shell's name for a pin, asked for once: the menu opens on the UI thread.
fn pin_name(entry: &str) -> Option<String> {
    static NAMES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let mut names = NAMES.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(n) = names.get(entry) {
        return Some(n.clone());
    }
    let name = icons::shell_name(entry).filter(|s| !s.trim().is_empty())?;
    names.insert(entry.to_string(), name.clone());
    Some(name)
}

fn load_pinned(pins_cfg: &[String]) -> Vec<StartApp> {
    pins_cfg
        .iter()
        .map(|entry| {
            let name = pin_name(entry).unwrap_or_else(|| fallback_name(entry));
            StartApp {
                name,
                target: entry.clone(),
                key: format!("start:pin:{}", entry.to_ascii_lowercase()),
                tool: false,
            }
        })
        .collect()
}

fn should_skip_name(lower: &str) -> bool {
    lower.starts_with("about ")
        || lower.contains("uninstall")
        || lower.contains("readme")
        || lower.contains("documentation")
        || lower.contains("website")
        || lower.contains("application verifier")
        || lower.contains("ahk2exe")
        || lower.contains("homepage")
        || lower.contains("home page")
        || lower.contains("release notes")
        || lower.contains("module docs")
        || lower.ends_with(" manuals")
        || lower.ends_with(" on the web")
        || lower.contains("administrative tools")
        || lower.ends_with(" help")
        || lower.ends_with(" manual")
}

/// Folders of the Start menu that hold tools, not apps.
const TOOL_FOLDERS: [&str; 8] = [
    "administrative tools", "windows administrative tools", "accessibility", "windows accessibility", "windows kits", "visual studio tools",
    "microsoft office tools", "java",
];

fn in_tool_folder(shortcut: &Path) -> bool {
    shortcut.parent().is_some_and(|p| p.components().any(|c| c.as_os_str().to_str().is_some_and(|n| TOOL_FOLDERS.contains(&n.to_ascii_lowercase().as_str()))))
}

/// Tools that lie among the apps, by what their names say.
fn is_tool_name(lower: &str) -> bool {
    const HAS: [&str; 23] = [
        "command prompt for", "native tools", "cross tools", "node.js command", "developer powershell", "powershell ise", "powershell (x86)",
        "package manager", "language preferences", "check for updates", "additional tools for", "reset preferences", " skinned", "private browsing",
        "window spy", "cert kit", "software development kit", "acrobat distiller", "duplexing wizard", "odbc data", "send to onenote",
        "steps recorder", "create usb recovery",
    ];
    // An interpreter's bare console.
    let console = lower == "node.js" || lower.strip_prefix("python 3.").is_some_and(|r| !r.contains("manual"));
    console || lower.starts_with("idle (") || lower.starts_with("what is new in") || HAS.iter().any(|h| lower.contains(h))
}

/// The same by app id, which has the program's place: Windows' own folders
/// hold tools, but for the few people know as apps.
fn is_tool_id(id: &str) -> bool {
    const WINDOWS: [&str; 3] = ["{1ac14e77-02e7-4e5d-b744-2eb1ae5198b7}", "{d65231b0-b2f1-4857-a4ce-a8e7c6ea7d27}", "{f38bf404-1d43-42f2-9305-67de0b28fc23}"];
    const KNOWN: [&str; 5] = ["cmd.exe", "powershell.exe", "notepad.exe", "mspaint.exe", "taskmgr.exe"];
    let id = id.to_ascii_lowercase();
    let known = id.starts_with(WINDOWS[0]) && id.rsplit('\\').next().is_some_and(|n| KNOWN.contains(&n));
    (WINDOWS.iter().any(|w| id.starts_with(w)) && !known)
        || id.starts_with("microsoftwindows.client.")
        || id == "microsoft.windows.administrativetools"
        || id == "microsoft.windows.mediaplayer32"
}

/// Whether an app id is only the place of something to read.
pub fn is_document(id: &str) -> bool {
    let ext = Path::new(id).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    id.contains('\\') && ["txt", "rtf", "htm", "html", "chm", "hlp", "pdf", "url", "md"].contains(&ext.as_str())
}

fn scan_uwp_apps(out: &mut Vec<StartApp>, seen: &mut HashSet<String>) {
    let Ok(output) = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            // UTF-8, or "®" and other alphabets come as something else.
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { \"$($_.Name)`t$($_.AppID)\" }",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some((raw_name, raw_id)) = line.split_once('\t') else { continue };
        let name = raw_name.trim();
        let app_id = raw_id.trim();
        // A link to a web page isn't an app.
        if name.is_empty() || app_id.is_empty() || app_id.starts_with("http://") || app_id.starts_with("https://") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if should_skip_name(&lower) {
            continue;
        }
        // A manual or a page: its shortcut goes too.
        if is_document(app_id) {
            out.retain(|a| a.name.to_ascii_lowercase() != lower);
            continue;
        }
        // Its shortcut may lie in a folder that doesn't tell.
        if is_tool_id(app_id) {
            out.iter_mut().filter(|a| a.name.to_ascii_lowercase() == lower).for_each(|a| a.tool = true);
        }
        if seen.insert(lower) {
            let target = format!(r"shell:AppsFolder\{app_id}");
            out.push(StartApp {
                name: name.to_string(),
                key: format!("start:uwp:{}", app_id.to_ascii_lowercase()),
                tool: is_tool_name(&name.to_ascii_lowercase()) || is_tool_id(app_id),
                target,
            });
        }
    }
}

fn walk_shortcuts(dir: &Path, out: &mut Vec<StartApp>, seen: &mut HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let skip = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("startup"));
            if !skip {
                walk_shortcuts(&path, out, seen);
            }
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let lower = stem.to_ascii_lowercase();
        let tool = is_tool_name(&lower) || in_tool_folder(&path);
        if should_skip_name(&lower) {
            continue;
        }
        if seen.insert(lower) {
            let target = path.to_string_lossy().into_owned();
            out.push(StartApp {
                name: stem.to_string(),
                key: format!("start:lnk:{}", target.to_ascii_lowercase()),
                tool,
                target,
            });
        }
    }
}

/// What a name is listed under: its first letter, or "#" for anything else.
fn first_letter(name: &str) -> Option<String> {
    let c = name.trim().chars().next()?;
    Some(if c.is_alphabetic() { c.to_uppercase().collect() } else { "#".into() })
}

fn fallback_name(entry: &str) -> String {
    Path::new(entry)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(entry)
        .to_string()
}

/// `found_icons`: the icons of what was found, by its place in the list.
pub fn paint(p: &mut Painter, state: &mut StartState, tile_icons: &[Option<ID2D1Bitmap1>], found_icons: &HashMap<usize, ID2D1Bitmap1>, theme: &Theme) {
    let t = theme.text;
    let muted = Rgba(t.0, t.1, t.2, 0x96);
    let faint = Rgba(t.0, t.1, t.2, 0x1A);
    let accent = theme.accent;
    let mut labels = std::mem::take(&mut state.labels);

    let search = state.layout().search;
    let query_rect = RectF {
        x: search.x + 36.0,
        y: search.y,
        w: search.w - 72.0,
        h: search.h,
    };
    let query_st = TextStyle { size: 13.0, color: t, align: Align::Left, ..TextStyle::default() };
    let target_caret_x = (query_rect.x + p.caret_after(&state.query, &query_st)).min(query_rect.x + query_rect.w - 2.0);
    state.caret_target_x = target_caret_x;
    if !state.caret_init {
        state.caret_x = target_caret_x;
        state.caret_init = true;
    }

    let l = state.cached_layout();

    // --- Capsule Pill Search Box ---
    let pill_r = l.search.h * 0.5;
    let focus = ease_out_cubic(state.search_focus_anim);
    let pulse = state.search_pulse;
    let search_fill_a = 0.08 + 0.04 * focus + 0.05 * pulse;
    p.round_rect(l.search, pill_r, with_alpha(t, search_fill_a));

    if pulse > 0.005 {
        p.push_clip(l.search);
        let ripple_r = 24.0 + (1.0 - pulse) * 140.0;
        p.glow(state.search_pulse_x, l.search.y + l.search.h * 0.5, ripple_r, with_alpha(accent, 0.22 * pulse));
        p.pop_clip();
    }

    let border_c = if pulse > 0.05 {
        with_alpha(accent, 0.45 + 0.40 * pulse)
    } else {
        with_alpha(t, 0.14 + 0.12 * focus)
    };
    p.round_rect_stroke(l.search, pill_r, 1.0, border_c);

    let mag_c = if pulse > 0.05 {
        with_alpha(accent, 0.90)
    } else {
        with_alpha(t, 0.60 + 0.25 * focus)
    };
    p.icon('\u{E721}', RectF { x: l.search.x + 12.0, y: l.search.y, w: 18.0, h: l.search.h }, 13.5, mag_c);

    p.push_clip(query_rect);
    if state.query.is_empty() {
        let ph_st = TextStyle { size: 13.0, color: muted, align: Align::Left, ..TextStyle::default() };
        p.text(tr("Search apps, settings and files"), RectF { x: query_rect.x + 4.0, w: (query_rect.w - 4.0).max(0.0), ..query_rect }, &ph_st);
    } else {
        p.text(&state.query, query_rect, &query_st);
    }

    if focus > 0.05 {
        let t_blink = state.caret_reset_at.elapsed().as_secs_f32();
        let breath = if t_blink < 0.45 {
            1.0
        } else {
            let phase = (t_blink - 0.45) * std::f32::consts::TAU / 1.05;
            0.5 + 0.5 * phase.cos()
        };
        let caret_h = 16.0;
        let caret_r = RectF {
            x: state.caret_x,
            y: l.search.y + (l.search.h - caret_h) * 0.5,
            w: 1.6,
            h: caret_h,
        };
        p.round_rect(caret_r, 0.8, with_alpha(t, breath * focus * 0.96));
    }
    p.pop_clip();

    if state.hover_zone == Some(HoverZone::Header)
        && state.hover_alpha > 0.01
        && let Some(hr) = state.hover_rect
    {
        p.round_rect(hr, 8.0, with_alpha(t, 0.14 * state.hover_alpha));
    }

    if let Some(cr) = l.clear {
        p.icon('\u{E711}', cr, 10.5, with_alpha(t, 0.70 * state.clear_anim));
    }

    // --- What was found, or the apps ---
    let finding = state.is_finding();
    if finding && let Some(f) = &state.finder {
        let room = RectF { w: l.header.w, ..l.header };
        // Before anything is typed there is nothing to filter: more room.
        let chips = f.paint(p, room, l.grid, theme, &|i| found_icons.get(&i).cloned());
        state.chips = chips;
    }
    let l = state.cached_layout();

    // --- Section Heading + Pinned/All Toggle Pill ---
    let head_st = TextStyle { size: 12.0, weight: 600, color: Rgba(t.0, t.1, t.2, 0xC8), align: Align::Left, ..TextStyle::default() };
    let head_r = RectF { x: l.header.x + 4.0, w: l.header.w - 94.0, ..l.header };
    if !finding {
        p.text(state.heading(), head_r, &head_st);
    } else if !state.is_searching() {
        p.text(tr("Search"), head_r, &head_st);
    }
    if state.visible_count() > 0 && !finding {
        let x = p.text_width(state.heading(), &head_st) + 8.0;
        let count_st = TextStyle { size: 11.5, color: with_alpha(t, 0.45), align: Align::Left, ..TextStyle::default() };
        p.text(&state.visible_count().to_string(), RectF { x: head_r.x + x, w: (head_r.w - x).max(0.0), ..head_r }, &count_st);
    }
    if !finding && !state.pinned.is_empty() {
        let tog_pressed = state.pressed == Some(StartHit::ToggleTab);
        let tog_a = if tog_pressed { 0.16 } else { 0.08 };
        p.round_rect(l.toggle, 8.0, with_alpha(t, tog_a));
        let tog_st = TextStyle { size: 11.5, color: t, align: Align::Center, ..TextStyle::default() };
        p.text(&state.toggle_label(), l.toggle, &tog_st);
    }

    // --- Clipped 4x4 App Grid ---
    p.push_clip(l.grid);

    if state.sel_alpha > 0.01
        && let Some(sr) = state.sel_rect
    {
        p.round_rect(sr, 10.0, with_alpha(t, 0.09 * state.sel_alpha));
        p.round_rect_stroke(sr, 10.0, 1.0, with_alpha(t, 0.24 * state.sel_alpha));
    }

    if state.hover_zone == Some(HoverZone::Grid)
        && state.hover_alpha > 0.01
        && let Some(hr) = state.hover_rect
    {
        p.round_rect(hr, 10.0, with_alpha(t, 0.12 * state.hover_alpha));
        p.sheen(hr, 10.0, t, (18.0 * state.hover_alpha).round() as u8);
    }

    let apps = state.filtered_apps();
    if finding {
        // Drawn above.
    } else if l.tiles.is_empty() {
        let empty_st = TextStyle { size: 12.5, color: muted, align: Align::Center, ..TextStyle::default() };
        p.text(tr("No matching apps"), l.grid, &empty_st);
    } else {
        let anim_elapsed = state.grid_anim_at.map_or(0.0, |at| at.elapsed().as_secs_f32());
        for ((idx, r), bmp) in l.tiles.iter().zip(tile_icons.iter()) {
            let prog = ease_out_cubic((anim_elapsed - entrance_delay(*idx)) / 0.20);
            let slide_y = (1.0 - prog) * 10.0;
            let scale_in = 0.86 + 0.14 * prog;

            let is_pressed = state.pressed == Some(StartHit::App(*idx));
            let boost = state.tile_boosts.get(idx).copied().unwrap_or(0.0);
            let press_scale = if is_pressed { 1.0 - 0.10 * state.press_depth } else { 1.0 };
            let icon_size = (ICON + 4.0 * boost) * scale_in * press_scale;
            let lift_y = if is_pressed { state.press_depth } else { 0.0 };
            let icon_cx = r.x + r.w * 0.5;
            let icon_cy = r.y + ICON_TOP + ICON * 0.5 + slide_y + lift_y;
            let icon_r = RectF { x: icon_cx - icon_size * 0.5, y: icon_cy - icon_size * 0.5, w: icon_size, h: icon_size };
            let icon_a = prog * edge_alpha(icon_cy, l.grid);
            if let Some(bmp) = bmp {
                p.fast_image(bmp, icon_r, icon_a);
            } else {
                p.round_rect(icon_r, 9.0, with_alpha(t, 0.10 * icon_a));
                p.icon_smooth('\u{E74C}', icon_r, 17.0 * scale_in, with_alpha(t, 0.60 * icon_a));
            }

            let Some(app) = apps.get(*idx) else { continue };
            let label_y = r.y + ICON_TOP + ICON + LABEL_GAP + slide_y;
            if !labels.contains_key(&app.name) {
                let st = TextStyle { size: 11.5, color: t, align: Align::Center, ..TextStyle::default() };
                if let Some(made) = p.label(&app.name, (r.w - 8.0).max(1.0), LABEL_LINES_H, &st) {
                    labels.insert(app.name.clone(), made);
                }
            }
            if let Some(label) = labels.get(&app.name) {
                // Its first line decides: that one every name has.
                p.draw_lines_smooth(label, r.x + 4.0, label_y, with_alpha(t, 0.94 * prog * edge_alpha(label_y + 8.0, l.grid)));
            }
        }
    }
    p.pop_clip();

    // --- Interactive Scrollbar (widens on hover/drag) ---
    if let (Some(track), Some(thumb)) = (l.scroll_track, l.scroll_thumb) {
        let sb_w = 3.5 + 2.5 * state.scroll_hover;
        let sb_x = track.x + (track.w - sb_w) * 0.5;
        if state.scroll_hover > 0.02 {
            p.round_rect(
                RectF { x: sb_x, y: track.y, w: sb_w, h: track.h },
                sb_w * 0.5,
                with_alpha(t, 0.08 * state.scroll_hover),
            );
        }
        let thumb_a = if state.dragging_scroll { 0.62 } else { 0.28 + 0.24 * state.scroll_hover };
        p.round_rect(
            RectF { x: sb_x, y: thumb.y, w: sb_w, h: thumb.h },
            sb_w * 0.5,
            with_alpha(t, thumb_a),
        );
    }

    // While the scrollbar is dragged, the letter the list has come to.
    let letter_a = if state.dragging_scroll && state.tab == StartTab::All && !finding { state.scroll_hover } else { 0.0 };
    if letter_a > 0.02
        && let Some(thumb) = l.scroll_thumb
        && let Some(letter) = l.tiles.first().and_then(|(i, _)| apps.get(*i)).and_then(|a| first_letter(&a.name))
    {
        let r = RectF { x: l.grid.x + l.grid.w - 44.0, y: thumb.y + thumb.h * 0.5 - 19.0, w: 38.0, h: 38.0 };
        p.round_rect(r, 19.0, Rgba(accent.0, accent.1, accent.2, (240.0 * letter_a) as u8));
        // Dark on a light accent, white on a dark one.
        let light = 0.299 * f32::from(accent.0) + 0.587 * f32::from(accent.1) + 0.114 * f32::from(accent.2) > 140.0;
        let ink = if light { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) };
        let st = TextStyle { size: 17.0, weight: 600, color: with_alpha(ink, letter_a), align: Align::Center, ..TextStyle::default() };
        p.text(&letter, r, &st);
    }

    // --- Hairline Divider + Clean Footer (Settings + Power Icons) ---
    p.round_rect(l.divider, 0.5, faint);

    if state.hover_zone == Some(HoverZone::Footer)
        && state.hover_alpha > 0.01
        && let Some(hr) = state.hover_rect
    {
        p.round_rect(hr, 8.0, with_alpha(t, 0.14 * state.hover_alpha));
    }

    // Settings pill button (left)
    let set_pressed = state.pressed == Some(StartHit::Settings);
    let set_nudge = if set_pressed { 1.0 * state.press_depth } else { 0.0 };
    p.round_rect(l.settings, 8.0, with_alpha(t, if set_pressed { 0.14 } else { 0.06 }));
    let set_st = TextStyle { size: 12.0, color: t, align: Align::Left, ..TextStyle::default() };
    // The gear and the word together sit in the middle.
    const GEAR: f32 = 16.0;
    const GEAR_GAP: f32 = 7.0;
    let word_w = (p.text_width(tr("Settings"), &set_st).ceil() + 1.0).min(l.settings.w - GEAR - GEAR_GAP - 12.0);
    let row = RectF { x: l.settings.x + (l.settings.w - GEAR - GEAR_GAP - word_w) / 2.0, y: l.settings.y + set_nudge, ..l.settings };
    p.icon('\u{E713}', RectF { w: GEAR, ..row }, 13.5, t);
    p.text(tr("Settings"), RectF { x: row.x + GEAR + GEAR_GAP, w: word_w, ..row }, &set_st);

    // Subtle status hint in the middle of the footer (hovered power action or Confirm? prompt)
    let hint_text = if let Some(act) = state.confirm_power {
        Some((trf("Click again: {}", &[&act.label()]), Rgba(0xFF, 0xAA, 0xAA, 0xFF)))
    } else if let Some(StartHit::Power(act)) = state.hover_hit {
        Some((act.label().to_string(), muted))
    } else if let Some(h) = state.finder.as_ref().filter(|_| finding).and_then(Finder::hint) {
        Some((h.to_string(), muted))
    } else {
        None
    };
    if let Some((msg, color)) = hint_text {
        let hint_x = l.settings.x + l.settings.w + 8.0;
        let hint_w = (l.power[0].1.x - hint_x - 8.0).max(0.0);
        let hint_st = TextStyle { size: 11.0, color, align: Align::Right, ..TextStyle::default() };
        p.text(&msg, RectF { x: hint_x, y: l.settings.y, w: hint_w, h: l.settings.h }, &hint_st);
    }

    // Compact icon-only power buttons (right), on one plate like Settings
    let (first, last) = (l.power[0].1, l.power[l.power.len() - 1].1);
    p.round_rect(RectF { x: first.x - 2.0, y: l.settings.y, w: last.x + last.w - first.x + 4.0, h: l.settings.h }, 8.0, with_alpha(t, 0.06));
    for (action, r) in l.power {
        let confirming = state.confirm_power == Some(action);
        let is_pressed = state.pressed == Some(StartHit::Power(action));
        let y_nudge = if is_pressed { 1.0 * state.press_depth } else { 0.0 };

        if confirming {
            let phase = state.confirm_at.elapsed().as_secs_f32() * std::f32::consts::TAU / 1.1;
            let pulse_c = 0.5 + 0.5 * phase.sin();
            p.round_rect(r, 8.0, Rgba(0xEF, 0x44, 0x44, (58.0 + 36.0 * pulse_c) as u8));
            p.round_rect_stroke(r, 8.0, 1.0, Rgba(0xEF, 0x44, 0x44, (160.0 + 85.0 * pulse_c) as u8));
        }

        let icon_color = if confirming { Rgba(0xFF, 0x99, 0x99, 0xFF) } else { t };
        p.icon(action.glyph(), RectF { y: r.y + y_nudge, ..r }, 14.0, icon_color);
    }
    state.labels = labels;
    if let Some(m) = &mut state.menu {
        m.paint(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_apps(n: usize) -> Vec<StartApp> {
        (0..n)
            .map(|i| StartApp {
                name: format!("App {i:02}"),
                target: format!("C:\\Apps\\app{i}.exe"),
                key: format!("start:test:{i}"),
                tool: false,
            })
            .collect()
    }

    fn state_at(n: usize, now: Instant) -> StartState {
        let all = test_apps(n);
        let mut s = StartState {
            menu: None,
            tab: StartTab::All,
            query: String::new(),
            finder: None,
            search_first: false,
            chips: Vec::new(),
            pinned: Vec::new(),
            all,
            filtered: Vec::new(),
            warm_idx: 0,
            apps_version: 0,
            icons: icons::IconLoader::default(),
            scroll: Glide::default(),
            frames: None,
            pointer: None,
            was_gliding: false,
            labels: HashMap::new(),
            selected: 0,
            show_selection: false,
            confirm_power: None,
            last_tick: now,
            last_dt: 1.0 / 60.0,
            grid_anim_at: Some(now),
            grid_anim_done: false,
            caret_reset_at: now,
            last_caret_draw: now,
            confirm_at: now,
            dirty: true,
            dragging_scroll: false,
            scroll_hover: 0.0,
            search_focused: true,
            search_focus_anim: 0.0,
            search_pulse: 0.0,
            search_pulse_x: WIDTH * 0.5,
            clear_anim: 0.0,
            caret_x: PAD + 34.0,
            caret_target_x: PAD + 34.0,
            caret_init: false,
            hover_hit: None,
            hover_zone: None,
            hover_rect: None,
            hover_alpha: 0.0,
            tile_boosts: HashMap::new(),
            sel_rect: None,
            sel_alpha: 0.0,
            pressed: None,
            press_depth: 0.0,
            layout_cache: None,
            layout_computes: 0,
        };
        s.rebuild_filtered();
        s
    }

    fn settle(s: &mut StartState, mut now: Instant) -> Instant {
        for _ in 0..120 {
            now += Duration::from_millis(16);
            s.tick_at(now);
        }
        now
    }

    #[test]
    fn tools_stay_out_of_the_list() {
        for id in [r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\charmap.exe", r"{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}\odbcad32.exe", "MicrosoftWindows.Client.CBS_x!WindowsBackup"] {
            assert!(is_tool_id(id), "{id}");
        }
        for id in [r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\cmd.exe", r"{6D809377-6AF0-444B-8957-A3773F02200E}\Steam\Steam.exe", "MSEdge", "Microsoft.WindowsCalculator_x!App"] {
            assert!(!is_tool_id(id), "{id}");
        }
        for n in ["odbc data sources (32-bit)", "node.js command prompt", "python 3.15 (64-bit)", "office language preferences", "x64 native tools command prompt for vs"] {
            assert!(is_tool_name(n), "{n}");
        }
        for n in ["command prompt", "notepad", "nikon message center 2", "visual studio code", "git bash", "word"] {
            assert!(!is_tool_name(n), "{n}");
        }
        assert!(in_tool_folder(Path::new(r"C:\x\Programs\Administrative Tools\services.lnk")) && !in_tool_folder(Path::new(r"C:\x\Programs\Steam\Steam.lnk")));
        assert!(is_document(r"{6D80}\WinRAR\WhatsNew.txt") && !is_document(r"{6D80}\WinRAR\WinRAR.exe") && !is_document("com.example.md"));
        let mut s = state_at(3, Instant::now());
        s.all[1].tool = true;
        s.rebuild_filtered();
        assert_eq!(s.visible_count(), 2);
    }

    #[test]
    fn tick_converges_and_throttles_idle_caret_redraws() {
        let t0 = Instant::now();
        let mut s = state_at(24, t0);

        // Entrance animation and focus glow keep tick active initially.
        assert!(s.tick_at(t0 + Duration::from_millis(16)));
        assert!(s.tick_at(t0 + Duration::from_millis(200)));

        // Once settled, animations converge cleanly to their exact targets.
        let mut now = settle(&mut s, t0 + Duration::from_millis(200));
        assert!(s.grid_anim_done);
        assert_eq!(s.search_focus_anim, 1.0);
        assert_eq!(s.scroll.pos(), 0.0);

        // Immediately after a caret draw, rapid 240 Hz ticks (4 ms) do not redraw.
        now += CARET_IDLE_INTERVAL;
        assert!(s.tick_at(now));
        let mut redraws = 0;
        for _ in 0..240 {
            now += Duration::from_millis(4);
            if s.tick_at(now) {
                redraws += 1;
            }
        }
        // ~1 second at 55 ms interval -> ~17-18 redraws instead of 240.
        assert!((15..=20).contains(&redraws), "expected ~15-20 Hz idle caret redraws, got {redraws}");
    }

    #[test]
    fn user_input_triggers_immediate_redraw_and_converges() {
        let t0 = Instant::now();
        let mut s = state_at(32, t0);
        let mut now = settle(&mut s, t0);

        // Advance right after a caret redraw so idle ticks return false.
        now += CARET_IDLE_INTERVAL;
        assert!(s.tick_at(now));
        now += Duration::from_millis(4);
        assert!(!s.tick_at(now));

        // Hover triggers immediate redraw and converges.
        s.set_hover(Some(StartHit::App(0)));
        now += Duration::from_millis(4);
        assert!(s.tick_at(now));
        now = settle(&mut s, now);
        assert_eq!(s.hover_alpha, 1.0);
        assert_eq!(s.tile_boosts.get(&0).copied(), Some(1.0));

        // Scroll wheel triggers immediate redraw and converges.
        assert!(s.scroll_by_delta(-120));
        now += Duration::from_millis(4);
        assert!(s.tick_at(now));
        now = settle(&mut s, now);
        assert_eq!(s.scroll.pos(), ROW_H, "one notch, one whole row");

        // Keyboard selection triggers immediate redraw.
        assert!(s.move_selection(1));
        now += Duration::from_millis(4);
        assert!(s.tick_at(now));
    }

    #[test]
    fn caret_x_converges_without_getting_stuck() {
        let t0 = Instant::now();
        let mut s = state_at(8, t0);
        let mut now = settle(&mut s, t0);

        // Simulate paint() initializing caret and then measuring a wider query.
        s.caret_init = true;
        s.caret_x = 54.0;
        s.caret_target_x = 120.0;

        // Even within the caret throttle window, caret_x movement forces full-rate ticks.
        let mut steps = 0;
        while s.caret_x != s.caret_target_x && steps < 100 {
            now += Duration::from_millis(16);
            assert!(s.tick_at(now));
            steps += 1;
        }
        assert_eq!(s.caret_x, 120.0);
        assert!(steps > 0 && steps < 100);
    }

    #[test]
    fn power_confirm_keeps_pulse_animating_until_cleared() {
        let t0 = Instant::now();
        let mut s = state_at(8, t0);
        let mut now = settle(&mut s, t0);

        // First click on Restart arms confirmation pulse.
        assert!(!s.click_power(PowerAction::Restart));
        for _ in 0..5 {
            now += Duration::from_millis(4);
            assert!(s.tick_at(now));
        }

        // Clearing confirmation allows idle throttling to resume.
        s.confirm_power = None;
        now += CARET_IDLE_INTERVAL;
        assert!(s.tick_at(now));
        now += Duration::from_millis(4);
        assert!(!s.tick_at(now));
    }

    #[test]
    fn entrance_animation_completes_across_repeated_openings() {
        let t0 = Instant::now();
        for run in 0..3 {
            let start = t0 + Duration::from_secs(run * 5);
            let mut s = state_at(20, start);
            // Simulate expensive pre-show work before the flyout becomes visible.
            s.grid_anim_at = None;
            let visible_at = start + Duration::from_millis(400);
            s.start_entrance_at(visible_at);

            assert!(s.is_entrance_animating());
            let tile_count = s.layout().tiles.len();
            let expected_dur = grid_anim_duration(tile_count);
            assert!((expected_dur - ((tile_count - 1) as f32 * 0.012 + 0.20)).abs() < 1e-6);

            // Halfway through the stagger, entrance is still animating and tick returns true.
            let mid = visible_at + Duration::from_millis((expected_dur * 500.0) as u64);
            assert!(s.tick_at(mid));
            assert!(s.is_entrance_animating());

            // At/past completion, the final tick still returns true and marks entrance done.
            let end = visible_at + Duration::from_millis((expected_dur * 1000.0).ceil() as u64 + 1);
            assert!(s.tick_at(end));
            assert!(!s.is_entrance_animating());
        }
    }

    #[test]
    fn icon_warming_defers_during_entrance_animation() {
        let t0 = Instant::now();
        let mut s = state_at(16, t0);
        s.grid_anim_at = None;
        s.start_entrance_at(t0);

        // Deferred throughout the 16-tile entrance stagger (15 * 12ms + 200ms = 380ms).
        assert!(s.is_entrance_animating());
        assert!(s.tick_at(t0 + Duration::from_millis(100)));
        assert!(s.is_entrance_animating());
        assert!(s.tick_at(t0 + Duration::from_millis(350)));
        assert!(s.is_entrance_animating());

        // Allowed once the entrance animation completes.
        assert!(s.tick_at(t0 + Duration::from_millis(390)));
        assert!(!s.is_entrance_animating());
    }

    #[test]
    fn layout_cache_reuses_when_unchanged_and_matches_uncached_geometry() {
        let t0 = Instant::now();
        let mut s = state_at(32, t0);
        assert_eq!(s.layout_computes, 0);

        // First call computes layout once; repeated layout/hit/tick calls reuse it.
        let first = s.layout().clone();
        assert_eq!(s.layout_computes, 1);
        assert_eq!(first, s.compute_layout());

        let _ = s.layout();
        let _ = s.hit(PAD + 20.0, PAD + SEARCH_H + GAP_Y + HEADER_H + 30.0);
        let _ = s.tick_at(t0 + Duration::from_millis(16));
        let _ = s.layout_and_apps();
        assert_eq!(s.layout_computes, 1);
        let cached = s.layout().clone();
        assert_eq!(cached, s.compute_layout());
    }

    #[test]
    fn layout_cache_invalidates_on_scroll_search_tab_and_pinned_changes() {
        let t0 = Instant::now();
        let mut s = state_at(32, t0);
        s.pinned = test_apps(4);
        s.tab = StartTab::Pinned;
        s.rebuild_filtered();

        // Initial pinned layout (4 items -> no scrollbar).
        let pinned_layout = s.layout().clone();
        assert_eq!(s.layout_computes, 1);
        assert!(pinned_layout.scroll_track.is_none());
        assert_eq!(pinned_layout, s.compute_layout());

        // Switching tab to All invalidates and produces 32-item layout with scrollbar.
        s.toggle_tab();
        let all_layout = s.layout().clone();
        assert_eq!(s.layout_computes, 2);
        assert!(all_layout.scroll_track.is_some());
        assert_eq!(all_layout, s.compute_layout());

        // Scrolling via drag_scroll invalidates and moves tiles/thumb identically to uncached.
        let track = all_layout.scroll_track.unwrap();
        s.drag_scroll(track.y + track.h * 0.75);
        let dragged_layout = s.layout().clone();
        assert_eq!(s.layout_computes, 3);
        assert_ne!(dragged_layout.tiles, all_layout.tiles);
        assert_eq!(dragged_layout, s.compute_layout());

        // Smooth wheel scroll invalidates during tick interpolation.
        assert!(s.scroll_by_delta(120));
        assert!(s.tick_at(t0 + Duration::from_millis(16)));
        assert_eq!(s.layout_computes, 4);
        let cached = s.layout().clone();
        assert_eq!(cached, s.compute_layout());

        // Searching invalidates (adds clear button, shrinks filtered count).
        assert!(s.push_char('0'));
        let search_layout = s.layout().clone();
        assert_eq!(s.layout_computes, 5);
        assert!(search_layout.clear.is_some());
        assert_eq!(search_layout, s.compute_layout());

        // Clearing search invalidates back to All tab without clear button.
        assert!(s.clear_query());
        let cleared_layout = s.layout().clone();
        assert_eq!(s.layout_computes, 6);
        assert!(cleared_layout.clear.is_none());
        assert_eq!(cleared_layout, s.compute_layout());

        // Pinned-app change invalidates and updates geometry cleanly.
        s.toggle_tab();
        let _ = s.layout();
        let before_pin_change = s.layout_computes;
        s.pinned.clear();
        s.rebuild_filtered();
        let after_pin_layout = s.layout().clone();
        assert_eq!(s.layout_computes, before_pin_change + 1);
        assert_eq!(after_pin_layout, s.compute_layout());
    }

    #[test]
    fn fade_timer_duration_covers_scaled_exit_animation_for_all_speeds() {
        use crate::config::BarSpeed;
        use super::super::flyout;

        for speed in [BarSpeed::Quick, BarSpeed::Normal, BarSpeed::Calm] {
            let pace = speed.pace();
            let anim_ms = crate::render::island::start_exit_ms(pace) as u32;
            let timer_ms = flyout::fade_ms(pace);
            assert!(
                timer_ms > anim_ms,
                "{speed:?}: fade timer ({timer_ms} ms) must exceed exit animation ({anim_ms} ms)"
            );
            assert!(
                timer_ms <= anim_ms + 80,
                "{speed:?}: fade timer ({timer_ms} ms) should not unnecessarily linger past exit ({anim_ms} ms)"
            );
        }
        assert!(flyout::fade_ms(BarSpeed::Quick.pace()) > 200, "at the quick speed too, it is seen to go");
        assert!(flyout::fade_ms(BarSpeed::Calm.pace()) > flyout::fade_ms(BarSpeed::Quick.pace()));
        assert!(flyout::fade_ms(0.0) < 100, "without animations, at once");
    }

    #[test]
    fn cold_icon_cache_peek_returns_none_without_mutating_cache() {
        let cache = icons::IconCache::default();
        assert!(!cache.contains("start:lnk:notepad", 32));
        assert!(cache.peek("start:lnk:notepad", 32).is_none());
        assert!(!cache.contains("start:lnk:notepad", 32));
    }

    #[test]
    fn an_icon_that_comes_later_is_drawn_and_only_one_in_view_asks_for_it() {
        let mut long = state_at(100, Instant::now());
        assert!(long.shows("start:test:0"));
        assert!(!long.shows("start:test:99"), "far below what is in view");

        // When settled, mark_dirty() has the menu drawn once more.
        let t0 = Instant::now();
        let mut s = state_at(24, t0);
        let mut now = settle(&mut s, t0);
        now += CARET_IDLE_INTERVAL;
        assert!(s.tick_at(now));
        now += Duration::from_millis(4);
        assert!(!s.tick_at(now));

        s.mark_dirty();
        now += Duration::from_millis(4);
        assert!(s.tick_at(now));
    }

    #[test]
    fn apps_found_while_the_menu_is_open_appear_and_the_selection_stays_on_its_app() {
        let mut s = state_at(6, Instant::now());
        s.pinned = vec![StartApp { name: "app 02".into(), target: "pin".into(), key: "start:pin:2".into(), tool: false }];
        s.show_selection = true;
        s.selected = 3;
        let mut found = test_apps(6);
        found.push(StartApp { name: "Aardvark".into(), target: "shell:AppsFolder\\a".into(), key: "start:uwp:a".into(), tool: false });
        s.set_found(&found);
        assert_eq!(s.visible_count(), 7, "the Store's app came, the pinned one is not doubled");
        assert_eq!(s.filtered[0].key, "start:uwp:a");
        assert_eq!(s.filtered[3].key, "start:pin:2", "the pin's own entry is kept");
        assert_eq!(s.app_at(s.selected).unwrap().name, "App 03");

        // Nothing selected, and fewer apps than before: still a valid place.
        s.show_selection = false;
        s.scroll.jump(9.0);
        s.set_found(&[]);
        assert_eq!((s.visible_count(), s.selected, s.scroll.target()), (1, 0, 0.0));
    }

    #[test]
    fn what_is_typed_can_be_pasted_and_taken_off_by_the_word() {
        let mut s = state_at(3, Instant::now());
        "a brown bear".chars().for_each(|c| assert!(s.push_char(c)));
        assert!(s.delete_word() && s.query == "a brown " && s.delete_word() && s.query == "a ");
        assert!(s.paste("fox\r\nand more") && s.query == "a fox");
        assert!(!s.paste("\r\n") && s.paste(&"x".repeat(500)));
        assert_eq!(s.query.chars().count(), QUERY_MOST);
        assert!(s.clear_query() && !s.delete_word());
    }

    #[test]
    fn a_notch_of_the_wheel_ends_on_a_whole_row_and_a_spun_wheel_goes_faster() {
        let at = |rows: f32| rows * ROW_H;
        assert_eq!(wheel_target(0.0, 0.0, -120), at(1.0));
        assert_eq!(wheel_target(at(0.2), at(1.0), -120), at(2.0), "the next notch adds a row");
        assert_eq!(wheel_target(at(0.2), at(2.0), -120), at(4.0), "far ahead already: two rows");
        // Left between rows by the scrollbar: on to the next whole one.
        assert_eq!(wheel_target(at(2.4), at(2.4), -120), at(3.0));
        assert_eq!(wheel_target(at(2.4), at(2.4), 120), at(2.0));
        // Turned back on the way: what was ahead is dropped.
        assert_eq!(wheel_target(at(2.4), at(6.0), 120), at(2.0));
        // A touchpad's piece is no notch.
        assert!((wheel_target(0.0, 0.0, -30) - at(0.25)).abs() < 0.01);
    }

    #[test]
    fn scrolling_starts_gently_and_never_goes_past_its_row() {
        let t0 = Instant::now();
        let mut s = state_at(100, t0);
        let mut now = settle(&mut s, t0);
        assert!(s.scroll_by_delta(-120));
        let (mut last, mut steps) = (0.0, Vec::new());
        for _ in 0..60 {
            now += Duration::from_millis(8);
            s.tick_at(now);
            steps.push(s.scroll.pos() - last);
            last = s.scroll.pos();
        }
        if crate::ui::hover::animations_on() {
            assert!(steps[0] < steps[3], "gets going, no jump: {:?}", &steps[..5]);
        }
        assert!(steps.iter().all(|d| *d >= 0.0), "never back");
        assert_eq!(last, ROW_H);
    }

    #[test]
    fn a_highlight_stays_on_its_tile_while_the_list_moves_and_ends_under_the_pointer() {
        let t0 = Instant::now();
        let mut s = state_at(100, t0);
        let mut now = settle(&mut s, t0);
        let first = s.layout().tiles[0].1;
        let (x, y) = (first.x + 20.0, first.y + 20.0);
        s.point_at(x, y);
        s.set_hover(Some(StartHit::App(0)));
        now = settle(&mut s, now);
        assert_eq!(s.hover_rect, Some(first));
        s.scroll_by_delta(-120);
        now += Duration::from_millis(16);
        s.tick_at(now);
        if s.scroll.moving() && s.hover_rect.is_some() {
            let r = s.hover_rect.unwrap();
            assert!((r.y - (first.y - s.scroll.pos())).abs() < 0.01, "with the tile, not after it");
        }
        settle(&mut s, now);
        // The pointer didn't move: the app that came under it is lit now.
        assert_eq!(s.hover_hit, Some(StartHit::App(COLS)));
        assert_eq!(s.hover_rect, Some(first));
    }

    #[test]
    fn the_grid_shows_whole_rows_and_fades_only_what_leaves() {
        let mut s = state_at(100, Instant::now());
        let l = s.layout().clone();
        assert_eq!(l.tiles.len(), PAGE_SIZE, "no sliver of a fifth row");
        assert!(l.grid.y + l.grid.h < l.divider.y && l.settings.y + l.settings.h <= HEIGHT - PAD + 0.01);
        for (_, r) in &l.tiles {
            assert_eq!(edge_alpha(r.y + ICON_TOP + ICON / 2.0, l.grid), 1.0);
            assert_eq!(edge_alpha(r.y + ICON_TOP + ICON + LABEL_GAP + 8.0, l.grid), 1.0);
        }
        assert_eq!(edge_alpha(l.grid.y, l.grid), 0.0);
        // The scrollbar has the margin to itself.
        let track = l.scroll_track.unwrap();
        assert!(l.tiles.iter().all(|(_, r)| r.x + r.w <= track.x));
    }

    #[test]
    fn links_and_manuals_are_no_apps_but_google_docs_is() {
        for n in ["Recuva Homepage", "Python 3.14 Manuals", "Python 3.14 Module Docs", "Release Notes", "Uninstall Foo"] {
            assert!(should_skip_name(&n.to_ascii_lowercase()), "{n}");
        }
        for n in ["Google Docs", "Notepad", "Home Assistant"] {
            assert!(!should_skip_name(&n.to_ascii_lowercase()), "{n}");
        }
        assert_eq!(first_letter("éclair").as_deref(), Some("É"));
        assert_eq!(first_letter("7-Zip").as_deref(), Some("#"));
    }

    /// The menu with made-up apps.
    fn made_up() -> StartState {
        const NAMES: [&str; 24] = [
            "Calculator", "Calendar", "Camera", "Clock", "Color Management Console", "Database Workbench Community", "Files", "Games",
            "Internationalisation", "Mail", "Maps", "Media Player", "Music", "Notepad", "Paint", "Photos",
            "Remote Desktop Connection", "Settings", "Snipping Tool", "Sound Recorder", "Terminal", "Videos", "Weather", "Writer",
        ];
        let long_ago = Instant::now() - Duration::from_secs(5);
        let mut s = state_at(0, long_ago);
        s.all = NAMES.iter().map(|n| StartApp { name: (*n).into(), target: String::new(), key: (*n).into(), tool: false }).collect();
        s.pinned = s.all[..3].to_vec();
        s.rebuild_filtered();
        settle(&mut s, long_ago);
        s
    }

    fn paint_made_up(p: &mut Painter, s: &mut StartState) {
        let theme = crate::config::Config::default().active_theme().clone();
        let glyphs = ['\u{E8EF}', '\u{E787}', '\u{E722}', '\u{E823}', '\u{E790}', '\u{E8B7}', '\u{E715}', '\u{E8D6}'];
        let tiles = s.layout().tiles.clone();
        let icons: Vec<_> = tiles
            .iter()
            .map(|(i, _)| {
                let c = Rgba(60 + (i * 37 % 150) as u8, 90 + (i * 53 % 120) as u8, 200 - (i * 29 % 120) as u8, 0xFF);
                Some(crate::ui::painter::shot::app_icon(p, 96, glyphs[i % glyphs.len()], c))
            })
            .collect();
        paint(p, s, &icons, &HashMap::new(), &theme);
    }

    #[test]
    fn a_right_click_opens_a_menu_that_takes_every_click_until_it_closes() {
        let mut s = made_up();
        let (i, r) = s.layout().tiles[1];
        let name = s.app_at(i).unwrap().name;
        assert!(s.open_menu(r.x + 20.0, r.y + 20.0, &[]), "{name}");
        assert_eq!(s.hit(r.x + 20.0, r.y + 20.0).map(|h| h.0), Some(StartHit::MenuAway), "nothing under it is pressed");
        assert!(s.close_menu() && !s.close_menu());
        assert_eq!(s.hit(r.x + 20.0, r.y + 20.0).map(|h| h.0), Some(StartHit::App(i)));
        assert!(!s.open_menu(1.0, 1.0, &[]), "there is no app");
        s.open_menu(r.x + 20.0, r.y + 20.0, &[]);
        s.push_char('a');
        assert!(s.menu.is_none(), "typing goes on searching");
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_start_menu_of_an_app() {
        let mut s = made_up();
        let (_, r) = s.layout().tiles[5];
        let dir = std::env::var("SystemRoot").unwrap();
        crate::ui::painter::shot::take("start-menu", WIDTH as u32, HEIGHT as u32, |p| {
            let room = RectF { x: 8.0, y: 8.0, w: WIDTH - 16.0, h: HEIGHT - 16.0 };
            let mut m = AppMenu::of_app(&format!(r"{dir}\System32\notepad.exe"), "Database Workbench Community", Some(&[]), (r.x + 50.0, r.y + 40.0), room);
            m.point_at(Some(1));
            s.menu = Some(m);
            paint_made_up(p, &mut s);
        });
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_start() {
        for (name, scroll, drag) in [("start", 0.0, false), ("start-scrolling", 0.45 * ROW_H, false), ("start-dragging", 1.3 * ROW_H, true)] {
            let mut s = made_up();
            s.scroll.jump(scroll);
            s.invalidate_layout();
            if drag {
                (s.dragging_scroll, s.scroll_hover) = (true, 1.0);
            } else {
                s.set_hover(Some(StartHit::App(5)));
                settle(&mut s, Instant::now());
            }
            crate::ui::painter::shot::take(name, WIDTH as u32, HEIGHT as u32, |p| paint_made_up(p, &mut s));
        }
    }

    /// "cal" typed letter by letter.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_start_search() {
        use crate::taskbar::startsearch::tests::{finder, typed};
        let looks = [("Calculator", '\u{E8EF}', Rgba(0x3C, 0x5A, 0xC8, 0xFF)), ("Calendar", '\u{E787}', Rgba(0x5F, 0x8F, 0xB0, 0xFF)), ("Calm Radio", '\u{E8D6}', Rgba(0xC8, 0x6A, 0x7A, 0xFF))];
        for i in 1..=3 {
            let mut s = made_up();
            let mut f = finder(&["Calculator", "Calendar", "Calm Radio"], &[r"C:\Users\Anna\Documents\calendar for the garden.docx", r"C:\Users\Anna\Music\Calm evening.mp3"]);
            typed(&mut f, &"cal"[..i]);
            (s.query, s.finder) = ("cal"[..i].into(), Some(f));
            s.invalidate_layout();
            settle(&mut s, Instant::now());
            std::thread::sleep(Duration::from_millis(400));
            crate::ui::painter::shot::clear(&format!("film-start-find-{i:03}"), WIDTH as u32, HEIGHT as u32, |p| {
                let mut icons = HashMap::new();
                for n in 0..20 {
                    let name = s.finder.as_ref().and_then(|f| f.found_at(n)).map(|f| f.name);
                    if let Some((_, glyph, c)) = looks.iter().find(|l| Some(l.0) == name.as_deref()) {
                        icons.insert(n, crate::ui::painter::shot::app_icon(p, 96, *glyph, *c));
                    }
                }
                let theme = crate::config::Config::default().active_theme().clone();
                paint(p, &mut s, &[], &icons, &theme);
            });
        }
    }

    /// Two turns of the wheel, a picture every 20 ms: the grid's way on its
    /// spring (`ui/glide.rs`).
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_start() {
        for i in 0..20 {
            let mut s = made_up();
            let t = 26.0 * 0.02 * i as f32;
            s.scroll.jump(2.0 * ROW_H * (1.0 - (1.0 + t) * (-t).exp()));
            s.invalidate_layout();
            crate::ui::painter::shot::clear(&format!("film-start-{i:03}"), WIDTH as u32, HEIGHT as u32, |p| paint_made_up(p, &mut s));
        }
    }
}
