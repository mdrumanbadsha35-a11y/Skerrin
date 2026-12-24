//! The app buttons: what a click does, the glass menus (right click on an
//! app or the dock, and "more"), the windows flyout, and where a minimised
//! window animates to.

use std::collections::HashMap;

use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DOWN, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, IsIconic, IsZoomed, KillTimer, SHELLHOOKINFO, SetTimer, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONUP, WM_TIMER,
};

use super::bar::{BarHit, ICON, TaskCell};
use super::flyout::{self, Flyout, FlyoutKind, MenuOf, MenuRowKind, RowHit};
use super::geometry;
use super::jumplist::{self, JumpAction};
use super::pins::{self, PinTarget};
use super::startmenu::{self, StartHit, StartState};
use super::startsearch::{self, Chosen};
use super::tasks::{self, Group, TaskClick, TaskWindow, after_start, click_action};
use super::tray::host::Icon;
use super::{Host, LANG_MS, TIMER_FADE, TIMER_LANG, TIMER_TRAY_MENU, WM_MOUSELEAVE, badges, icons, lang, point, relaunch, winwatch};
use crate::config::{BarApps, BarHide, Rgba};
use crate::events::AppEvent;
use crate::layout::{RectF, RectI};
use crate::log;
use crate::settings::edit::{save_key, toml_array};
use crate::ui::painter::{Align, TextStyle};
use crate::window::tray::TrayCommand;
use crate::i18n::{tr, trf};

/// The least size of the icon drawn grown under the pointer (px).
const LARGE_PX: i32 = 48;
/// The windows flyout lists at most this many.
const MAX_ROWS: usize = 12;
/// Segoe Fluent Icons' close glyph.
const GLYPH_CLOSE: char = '\u{E8BB}';
/// "End task": a stop sign.
const GLYPH_END: char = '\u{E71A}';
const CLOSE_SIZE: f32 = 10.0;
const ROW_TEXT: f32 = 13.0;
const HEADER_TEXT: f32 = 11.5;
const SEP_ALPHA: u8 = 0x22;
const ROW_INDENT: f32 = 12.0;
/// A menu line's leading icon or glyph (DIP), and the gap after it.
const MENU_ICON: f32 = 16.0;
const MENU_GLYPH: f32 = 14.0;
const MENU_GAP: f32 = 10.0;
/// Segoe Fluent Icons for the menus.
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_UNPIN: char = '\u{E77A}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_OPEN: char = '\u{E8A7}';
const GLYPH_TASKBAR: char = '\u{E75B}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_REFRESH: char = '\u{E72C}';
/// The pulse the island's own Task Manager tab wears too.
const GLYPH_TASK_MANAGER: char = '\u{E9D9}';
const TASK_MANAGER_EXE: &str = "taskmgr.exe";

/// A line of an app's right-click menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskLine {
    Pin,
    Unpin,
    CloseOne,
    CloseAll,
    /// Ends the app's programs, as Windows' taskbar can.
    EndTask,
}

impl TaskLine {
    fn label(self) -> &'static str {
        match self {
            TaskLine::Pin => k!("Pin to taskbar"),
            TaskLine::Unpin => k!("Unpin from taskbar"),
            TaskLine::CloseOne => k!("Close window"),
            TaskLine::CloseAll => k!("Close all windows"),
            TaskLine::EndTask => k!("End task"),
        }
    }

    fn glyph(self) -> char {
        match self {
            TaskLine::Pin => GLYPH_PIN,
            TaskLine::Unpin => GLYPH_UNPIN,
            TaskLine::CloseOne | TaskLine::CloseAll => GLYPH_CLOSE,
            TaskLine::EndTask => GLYPH_END,
        }
    }
}

/// An app's menu: pin or unpin, and close what is open; with `end_task`
/// (Windows' own switch for it), end it too.
fn task_lines(pinned: bool, windows: usize, end_task: bool) -> Vec<TaskLine> {
    let pin = if pinned { TaskLine::Unpin } else { TaskLine::Pin };
    let mut v = match windows {
        0 => vec![pin],
        1 => vec![pin, TaskLine::CloseOne],
        _ => vec![pin, TaskLine::CloseAll],
    };
    if windows > 0 && end_task {
        v.push(TaskLine::EndTask);
    }
    v
}

/// A line of the dock's own right-click menu: Islet's commands (also on
/// the tray icon's menu, which can be hidden), with the dock's own between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockLine {
    /// Install the update that is ready.
    Update,
    /// Windows' Task Manager, as on Windows' own taskbar menu.
    TaskManager,
    Settings,
    /// Pause the notch, or show it again while paused.
    Pause(bool),
    /// Turn the dock's auto-hide on or off.
    Autohide(bool),
    WindowsTaskbar,
    Restart,
    Quit,
}

impl DockLine {
    fn label(self) -> &'static str {
        match self {
            DockLine::Update => k!("Install update"),
            DockLine::TaskManager => k!("Task Manager"),
            DockLine::Settings => k!("Settings"),
            DockLine::Pause(paused) => if paused { k!("Show notch") } else { k!("Pause notch") },
            DockLine::Autohide(on) => if on { k!("Turn auto-hide on") } else { k!("Turn auto-hide off") },
            DockLine::WindowsTaskbar => k!("Show Windows' taskbar"),
            DockLine::Restart => k!("Restart"),
            DockLine::Quit => k!("Quit"),
        }
    }

    fn glyph(self) -> Option<char> {
        match self {
            DockLine::Update => None,
            DockLine::TaskManager => Some(GLYPH_TASK_MANAGER),
            DockLine::Settings => Some(GLYPH_SETTINGS),
            DockLine::Pause(paused) => Some(if paused { GLYPH_PLAY } else { GLYPH_PAUSE }),
            DockLine::Autohide(on) => Some(if on { GLYPH_UNPIN } else { GLYPH_PIN }),
            DockLine::WindowsTaskbar => Some(GLYPH_TASKBAR),
            DockLine::Restart => Some(GLYPH_REFRESH),
            DockLine::Quit => Some(GLYPH_CLOSE),
        }
    }

    fn cmd(self) -> MenuCmd {
        match self {
            DockLine::Update => MenuCmd::Run(TrayCommand::Update),
            DockLine::TaskManager => MenuCmd::Start(TASK_MANAGER_EXE.into()),
            DockLine::Settings => MenuCmd::Run(TrayCommand::OpenSettings),
            DockLine::Pause(_) => MenuCmd::Run(TrayCommand::TogglePause),
            DockLine::Autohide(on) => MenuCmd::SetAutohide(on),
            DockLine::WindowsTaskbar => MenuCmd::Run(TrayCommand::ShowWindowsTaskbar),
            DockLine::Restart => MenuCmd::Run(TrayCommand::Restart),
            DockLine::Quit => MenuCmd::Run(TrayCommand::Quit),
        }
    }
}

/// The dock menu's lines, top to bottom: a ready update first, Task Manager,
/// then Settings and Pause, auto-hide, Windows' taskbar back while ours replaces
/// it, and Restart and Quit last.
fn dock_lines(paused: bool, hides: bool, windows_taskbar: bool, update: bool) -> Vec<DockLine> {
    let mut v = Vec::new();
    if update {
        v.push(DockLine::Update);
    }
    v.push(DockLine::TaskManager);
    v.push(DockLine::Settings);
    v.push(DockLine::Pause(paused));
    v.push(DockLine::Autohide(!hides));
    if windows_taskbar {
        v.push(DockLine::WindowsTaskbar);
    }
    v.push(DockLine::Restart);
    v.push(DockLine::Quit);
    v
}

/// Whether "End task" is on in Windows (Settings, System, Advanced or For
/// developers). Newer Windows keeps it a key deeper than older.
fn windows_offers_end_task() -> bool {
    use crate::controls::registry::read_number;
    use windows::core::w;
    let name = w!("TaskbarEndTask");
    let now = read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings"), name);
    now.or_else(|| read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"), name)) == Some(1)
}

/// The programs to end, each once, from the app's windows' (process id,
/// program path). Never Islet (`own`), never Explorer (that would take
/// the desktop and taskbar down; its windows are closed instead), never a
/// host shared by many apps (ApplicationFrameHost carries every Store app's
/// frame), and never a process whose program couldn't be told: those windows
/// are closed instead.
fn to_end(running: &[(u32, &str)], own: u32) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    for &(pid, exe) in running {
        let name = exe.rsplit('\\').next().unwrap_or("");
        let explorer = name.eq_ignore_ascii_case("explorer.exe");
        let shared_host = name.eq_ignore_ascii_case("applicationframehost.exe");
        if pid != 0 && pid != own && !exe.is_empty() && !explorer && !shared_host && !v.contains(&pid) {
            v.push(pid);
        }
    }
    v
}

/// Ends a program the person asked to end. Fails quietly for ones running
/// as administrator.
fn end_program(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        match OpenProcess(PROCESS_TERMINATE, false, pid) {
            Ok(h) => {
                if let Err(e) = TerminateProcess(h, 1) {
                    log::debug(&format!("taskbar: end task failed: {e}"));
                }
                let _ = CloseHandle(h);
            }
            Err(e) => log::debug(&format!("taskbar: end task not allowed: {e}")),
        }
    }
}

/// Where to look for an app's icon, best first: its pin, its app id, its
/// program. For our own windows the program comes first: its embedded icon
/// is always current, unlike the package's logo.
fn icon_order(pin: Option<String>, entry: Option<String>, exe: &str, own_exe: &str, window: Option<String>, custom: Option<String>) -> Vec<String> {
    let ours = !exe.is_empty() && exe.eq_ignore_ascii_case(own_exe);
    let mut v: Vec<String> = Vec::with_capacity(5);
    if ours {
        v.push(exe.to_string());
    }
    // A program with no icon inside: its window's own comes first (#49).
    v.extend(window.filter(|_| !ours));
    v.extend(pin);
    // An icon the app set on its window: after the pin, as Windows' taskbar
    // keeps a pinned app's icon (#63).
    v.extend(custom.filter(|_| !ours));
    v.extend(entry);
    if !ours {
        v.push(exe.to_string());
    }
    v
}

/// Whether an app's button shows its window's own icon: when its program
/// has none inside (#49), or when the app set another one on its window
/// (picked in its settings, or a web app's, #63). An app that names itself
/// with an app id (a packaged app, a browser) keeps the icon Windows shows
/// for that id, as Windows' taskbar does.
fn uses_window_icon(program_has_icon: bool, named: bool, custom: bool) -> bool {
    !program_has_icon || (custom && !named)
}

/// What opens a running window's app: a packaged app or a browser's web app
/// (#54) by its id, else its program.
fn window_launch(w: &TaskWindow) -> Option<String> {
    match w.aumid.as_deref() {
        Some(id) if id.contains('!') || tasks::is_web_app(id) => Some(pins::entry_for_window(w)),
        _ if !w.exe.is_empty() => Some(w.exe.clone()),
        _ => Some(pins::entry_for_window(w)).filter(|e| !e.is_empty()),
    }
}

/// What a menu line does. Apps are named by group key: the list may change
/// while the menu is up.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum MenuCmd {
    TogglePin(String),
    CloseAll(String),
    EndTask(String),
    Launch(String),
    Jump(JumpAction),
    Open(String),
    Run(TrayCommand),
    SetAutohide(bool),
    /// Start this program (one already running then shows itself).
    Start(String),
    /// Type with this keyboard layout.
    Language(isize),
}

pub(super) struct MenuItem {
    kind: MenuRowKind,
    label: String,
    glyph: Option<char>,
    icon: Option<ID2D1Bitmap1>,
    /// The app in front, in the "more" list.
    bold: bool,
    cmd: Option<MenuCmd>,
}

impl MenuItem {
    fn item(label: String, glyph: Option<char>, icon: Option<ID2D1Bitmap1>, bold: bool, cmd: MenuCmd) -> Self {
        Self { kind: MenuRowKind::Item, label, glyph, icon, bold, cmd: Some(cmd) }
    }

    fn header(label: String) -> Self {
        Self { kind: MenuRowKind::Header, label, glyph: None, icon: None, bold: false, cmd: None }
    }

    fn separator() -> Self {
        Self { kind: MenuRowKind::Separator, label: String::new(), glyph: None, icon: None, bold: false, cmd: None }
    }
}

fn section_title(raw: &str) -> String {
    match raw {
        "Tasks" => tr("Tasks").to_string(),
        "Pinned" => tr("Pinned").to_string(),
        "Recent" => tr("Recent").to_string(),
        "Frequent" => tr("Frequent").to_string(),
        other => other.to_string(),
    }
}

pub(super) fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// An open flyout and what it shows.
/// An open flyout and what it shows.
pub(super) struct OpenFlyout {
    pub flyout: Flyout,
    /// The bar it hangs from, and its anchor (screen px).
    pub bar: usize,
    pub anchor: RectI,
    /// A windows flyout's windows, one per row.
    pub rows: Vec<isize>,
    /// A menu's lines.
    pub items: Vec<MenuItem>,
    pub menu_width: f32,
    pub hover: Option<RowHit>,
    /// Leave tracking is on.
    pub tracking: bool,
    /// The "^" flyout's icons, one per cell.
    pub tray: Vec<Icon>,
    pub start: Option<StartState>,
    pub start_hover: Option<StartHit>,
}

impl OpenFlyout {
    /// The "^" flyout with `tray`'s icons.
    pub fn tray(flyout: Flyout, bar: usize, anchor: RectI, tray: Vec<Icon>) -> OpenFlyout {
        OpenFlyout {
            flyout,
            bar,
            anchor,
            rows: Vec::new(),
            items: Vec::new(),
            menu_width: flyout::MENU_W,
            hover: None,
            tracking: false,
            tray,
            start: None,
            start_hover: None,
        }
    }

    pub fn start_menu(flyout: Flyout, bar: usize, anchor: RectI, state: StartState) -> OpenFlyout {
        OpenFlyout {
            flyout,
            bar,
            anchor,
            rows: Vec::new(),
            items: Vec::new(),
            menu_width: flyout::MENU_W,
            hover: None,
            tracking: false,
            tray: Vec::new(),
            start: Some(state),
            start_hover: None,
        }
    }

    pub(super) fn is_start(&self) -> bool {
        self.flyout.kind == FlyoutKind::Start
    }
    fn is_menu(&self) -> bool {
    matches!(self.flyout.kind, FlyoutKind::Menu(_))
}

pub(super) fn is_overflow(&self) -> bool {
    self.flyout.kind == FlyoutKind::TrayOverflow
}



    /// What is under a point (DIP), and the part a hover lights up.
    fn hit(&self, x: f32, y: f32) -> Option<(RowHit, RectF)> {
        if self.is_overflow() {
            let cells = flyout::overflow_cells(self.tray.len());
            let i = flyout::menu_hit(&cells, x, y)?;
            return Some((RowHit::Open(i), cells[i].inset(3.0)));
        }
        if self.is_menu() {
            let kinds: Vec<MenuRowKind> = self.items.iter().map(|it| it.kind).collect();
            let (rows, _) = flyout::menu_layout(&kinds, self.menu_width);
            let i = flyout::menu_hit_kinds(&rows, &kinds, x, y)?;
            return Some((RowHit::Open(i), rows[i]));
        }
        let rows = flyout::row_rects(self.rows.len(), flyout::LIST_W);
        let h = flyout::row_hit(&rows, x, y)?;
        Some((h, flyout::hit_rect(&rows, h)?))
    }
}

impl Host {
    /// One button per app, for a bar at `scale`.
    pub(super) fn task_cells(&mut self, i: usize) -> Vec<TaskCell> {
        let scale = self.bars[i].monitor.scale;
        let px = icons::native_icon_px(ICON, scale);
        let large_px = LARGE_PX.max(icons::native_icon_px(ICON * 2.0, scale));
        let active = self.tasks.active();
        let groups = self.bar_groups(i);
        let mut out = Vec::with_capacity(groups.len());
        for g in &groups {
            let sources = self.icon_sources(g);
            let is_active = active.is_some_and(|a| g.windows.contains(&a));
            let icon = self.icons.get(&self.dev, &g.key, &sources, px);
            let large = if self.cfg.zoom || is_active || self.bars[i].has_focus_level(&g.key) {
                self.icons.get_zoom(&self.dev, &g.key, &sources, px, large_px)
            } else {
                None
            };
            let unread = if self.cfg.badges { self.badges.count(&self.app_ids(g)) } else { 0 };
            out.push(TaskCell {
                key: g.key.clone(),
                icon,
                large,
                badge: badges::label(unread),
                running: !g.windows.is_empty(),
                active: is_active,
                flashing: g.flashing,
            });
        }
        out
    }

    /// Whether each dock shows only its own screen's windows.
    pub(super) fn apart(&self) -> bool {
        self.cfg.apps == BarApps::Screen && self.bars.len() > 1
    }

    /// The apps dock `i` shows, in order (a button's number is its index).
    pub(super) fn bar_groups(&self, i: usize) -> Vec<Group> {
        if !self.apart() {
            return self.tasks.groups().to_vec();
        }
        let id = &self.bars[i].monitor.id;
        // A window not placed yet shows everywhere rather than nowhere.
        tasks::on_screen(self.tasks.groups(), |w| self.screens.get(&w).is_none_or(|s| s == id))
    }

    /// The ids (lower case) an app's notifications can carry.
    pub(super) fn app_ids(&self, g: &Group) -> Vec<String> {
        let pin = self.pin_entry(g).and_then(|e| match pins::pin_target(&e) {
            PinTarget::App(id) => Some(id),
            PinTarget::Path(_) => None,
        });
        let windows = g.windows.iter().filter_map(|h| self.tasks.window(*h)?.aumid.clone());
        windows.chain(pin).chain([g.key.clone()]).map(|s| s.to_lowercase()).collect()
    }

    /// The app in front has shown what it had to say.
    pub(super) fn saw_active(&mut self) {
        let g = self.tasks.active().and_then(|a| self.tasks.group_of(a)).map(|k| self.tasks.groups()[k].clone());
        if let Some(g) = g {
            let ids = self.app_ids(&g);
            self.badges.saw(&ids);
        }
    }

    /// Win and a digit: app `n`, on the main dock.
    pub(super) fn on_number(&mut self, n: usize, new_window: bool) {
        let Some(i) = self.main_bar() else { return };
        let Some(g) = self.bar_groups(i).get(n).cloned() else { return };
        self.close_peek();
        match tasks::number_action(&g, self.tasks.active()) {
            _ if new_window => self.launch_group(&g),
            TaskClick::Launch => self.launch_group(&g),
            TaskClick::Activate(h) => winwatch::activate(h),
            TaskClick::Minimize(h) => winwatch::minimize(h),
        }
    }

    fn pin_entry(&self, g: &Group) -> Option<String> {
        let slot = g.pin?;
        self.cfg.pinned.as_ref()?.get(slot).cloned()
    }

    pub(super) fn first_window(&self, g: &Group) -> Option<&TaskWindow> {
        g.windows.first().and_then(|h| self.tasks.window(*h))
    }

    /// Where an app's icon can come from, best first.
    fn icon_sources(&self, g: &Group) -> Vec<String> {
        let own = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        match self.first_window(g) {
            Some(w) => {
                let has_icon = icons::has_icon(&w.exe);
                let named = w.aumid.as_deref().is_some_and(|id| !tasks::is_web_app(id));
                let custom = if has_icon && !named { icons::custom_window_icon(w.hwnd, &w.exe) } else { None };
                let window = (!has_icon).then(|| icons::window_source(w.hwnd));
                let custom = custom.filter(|_| uses_window_icon(has_icon, named, true)).map(|icon| icons::custom_source(w.hwnd, icon));
                let mut v = icon_order(self.pin_entry(g), Some(pins::entry_for_window(w)), &w.exe, &own, window, custom);
                // As on Windows: the icon the window asks for (a browser
                // profile's, with its picture), unless it's under a pin.
                if let Some(icon) = self.own_relaunch(g).and_then(relaunch::icon) {
                    v.insert(0, icon);
                }
                v
            }
            None => self.pin_entry(g).into_iter().collect(),
        }
    }

    /// The window whose own icon, name and command the button takes, as on
    /// Windows' taskbar: an unpinned app's first window, when it names its
    /// own app id (they come with one).
    fn own_relaunch(&self, g: &Group) -> Option<isize> {
        let w = self.first_window(g).filter(|_| g.pin.is_none())?;
        w.aumid.as_ref().filter(|a| !a.is_empty()).map(|_| w.hwnd)
    }

    /// What opens the app (and what pinning it saves): its pin, else its
    /// packaged app id, else its program.
    pub(super) fn launch_entry(&self, g: &Group) -> Option<String> {
        if let Some(e) = self.pin_entry(g) {
            return Some(e);
        }
        window_launch(self.first_window(g)?)
    }

    /// The app's name as Start shows it, else its window's title, else its
    /// program's.
    fn group_name(&self, g: &Group) -> String {
        if let Some(name) = self.own_relaunch(g).and_then(|h| relaunch::of_window(h)?.1) {
            return name;
        }
        let shell = self
            .pin_entry(g)
            .into_iter()
            .chain(self.first_window(g).map(pins::entry_for_window))
            .filter(|e| matches!(pins::pin_target(e), PinTarget::App(_)) || e.to_lowercase().ends_with(".lnk"))
            .find_map(|e| icons::shell_name(&e));
        shell
            .or_else(|| self.first_window(g).map(|w| w.title.clone()).filter(|t| !t.is_empty()))
            .or_else(|| self.pin_entry(g).and_then(|e| icons::shell_name(&e)))
            .or_else(|| self.first_window(g).and_then(|w| std::path::Path::new(&w.exe).file_stem().map(|s| s.to_string_lossy().into_owned())))
            .unwrap_or_else(|| g.key.clone())
    }

    /// The application's own display name for the menu's launch row (never a
    /// document or channel window title).
    fn app_menu_name(&self, g: &Group) -> String {
        if let Some(name) = self.own_relaunch(g).and_then(|h| relaunch::of_window(h)?.1) {
            return name;
        }
        let shell = self
            .pin_entry(g)
            .into_iter()
            .chain(self.first_window(g).map(pins::entry_for_window))
            .filter(|e| matches!(pins::pin_target(e), PinTarget::App(_)) || e.to_lowercase().ends_with(".lnk"))
            .find_map(|e| icons::shell_name(&e));
        let exe = self
            .first_window(g)
            .map(|w| w.exe.clone())
            .filter(|e| !e.is_empty())
            .or_else(|| self.pin_entry(g).and_then(|e| pins::keys_for(&e).exe));
        shell
            .or_else(|| exe.as_deref().and_then(crate::taskmgr::sys::file_description))
            .or_else(|| exe.as_deref().and_then(|p| std::path::Path::new(p).file_stem().map(|s| s.to_string_lossy().into_owned())))
            .unwrap_or_else(|| self.group_name(g))
    }

    /// A left click on app `g`.
    pub(super) fn click_task(&mut self, i: usize, g: usize, start_was_open: bool) {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return };
        // More windows than fit as previews: only a list can offer them.
        if group.windows.len() > 1
            && !self.previews_fit(i, group.windows.len())
            && let Some(a) = self.bars[i].part_on_screen(BarHit::Task(g))
        {
            return self.toggle_windows_flyout(i, &group.key, a);
        }
        let latest = winwatch::topmost(&group.windows);
        self.close_peek();
        match after_start(click_action(&group, self.tasks.active(), latest, winwatch::is_minimised), start_was_open) {
            TaskClick::Launch => self.launch_group(&group),
            TaskClick::Activate(h) => winwatch::activate(h),
            TaskClick::Minimize(h) => winwatch::minimize(h),
        }
    }

    /// Opens the app (a new window when it's running).
    pub(super) fn launch_group(&self, g: &Group) {
        // A window that says how it's reopened (a browser: in its profile).
        if let Some((l, _)) = self.own_relaunch(g).and_then(relaunch::of_window)
            && relaunch::open(&l)
        {
            return;
        }
        let Some(e) = self.launch_entry(g) else { return };
        if !pins::launch(&e)
            && let Some(w) = self.first_window(g)
            && !w.exe.is_empty()
            && w.exe != e
        {
            pins::launch(&w.exe);
        }
    }

    /// Right click on app `g`: Jump List (if any), launch new window, pin or
    /// unpin, and close its windows.
    pub(super) fn task_menu(&mut self, i: usize, g: usize) {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return };
        let key = group.key.clone();
        let jl = jumplist::load_for_group(self.first_window(&group), self.pin_entry(&group).as_deref());
        // The icons have their own time: a slow list doesn't take it.
        let deadline = std::time::Instant::now() + jumplist::LOAD_BUDGET;
        let anchor = self.bars[i].part_on_screen(BarHit::Task(g));
        let base_lines = task_lines(group.pin.is_some(), group.windows.len(), windows_offers_end_task());
        let fixed_items = 1 + base_lines.len();
        let section_meta: Vec<(usize, bool, bool)> = jl
            .sections
            .iter()
            .map(|s| (s.items.len(), s.title == "Tasks", !s.title.is_empty()))
            .collect();
        let keep = if let Some(a) = anchor {
            let max_h = flyout::menu_max_height(a, self.bars[i].monitor.rect, self.bars[i].monitor.scale, self.bars[i].side);
            flyout::fit_jump_sections(&section_meta, fixed_items, max_h)
        } else {
            section_meta.iter().map(|s| s.0).collect()
        };
        let fitted: Vec<_> = jl
            .sections
            .into_iter()
            .zip(keep)
            .filter_map(|(mut s, k)| {
                if k == 0 {
                    return None;
                }
                s.items.truncate(k);
                Some(s)
            })
            .collect();
        let has_jump = !fitted.is_empty();
        let icon_px = icons::native_icon_px(MENU_ICON, self.bars[i].monitor.scale);
        let app_icon = self.icons.get(&self.dev, &group.key, &self.icon_sources(&group), icon_px);

        let mut items = Vec::new();
        for (idx, section) in fitted.into_iter().enumerate() {
            if idx > 0 {
                items.push(MenuItem::separator());
            }
            if !section.title.is_empty() {
                items.push(MenuItem::header(section_title(&section.title)));
            }
            for item in section.items {
                let icon = if std::time::Instant::now() < deadline {
                    jumplist::load_item_icon(&self.dev, &item, icon_px).or_else(|| app_icon.clone())
                } else {
                    app_icon.clone()
                };
                items.push(MenuItem::item(item.label, None, icon, false, MenuCmd::Jump(item.action)));
            }
        }
        if has_jump {
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::item(self.app_menu_name(&group), None, app_icon, false, MenuCmd::Launch(key.clone())));
        for l in base_lines {
            let cmd = match l {
                TaskLine::Pin | TaskLine::Unpin => MenuCmd::TogglePin(key.clone()),
                TaskLine::CloseOne | TaskLine::CloseAll => MenuCmd::CloseAll(key.clone()),
                TaskLine::EndTask => MenuCmd::EndTask(key.clone()),
            };
            items.push(MenuItem::item(tr(l.label()).to_string(), Some(l.glyph()), None, false, cmd));
        }

        let width = if has_jump { flyout::MENU_TASK_W } else { flyout::MENU_W };
        self.toggle_menu(i, MenuOf::Task(key), items, anchor, width);
    }

    /// The apps that didn't fit, with their icons; picking one acts like a
    /// click on it.
    pub(super) fn more_menu(&mut self, i: usize) {
        let shown = self.bars[i].shown_tasks();
        let hidden: Vec<Group> = self.bar_groups(i).into_iter().skip(shown).collect();
        if hidden.is_empty() {
            return;
        }
        let px = icons::native_icon_px(MENU_ICON, self.bars[i].monitor.scale);
        let active = self.tasks.active();
        let mut items = Vec::with_capacity(hidden.len());
        for g in &hidden {
            let sources = self.icon_sources(g);
            let icon = self.icons.get(&self.dev, &g.key, &sources, px);
            items.push(MenuItem::item(
                self.group_name(g),
                None,
                icon,
                active.is_some_and(|a| g.windows.contains(&a)),
                MenuCmd::Open(g.key.clone()),
            ));
        }
        let anchor = self.bars[i].part_on_screen(BarHit::More);
        self.toggle_menu(i, MenuOf::More, items, anchor, flyout::MENU_W);
    }

    /// The keyboard languages, the one in use in bold; picking one switches.
    pub(super) fn lang_menu(&mut self, i: usize) {
        // The menu takes the focus: the switch goes to the app in front now.
        let front = winwatch::foreground().filter(|h| !self.is_ours(*h)).or(self.front);
        self.lang_target = front.unwrap_or_default();
        let items = lang::rows(&lang::installed(), lang::current_hkl())
            .into_iter()
            .map(|(hkl, label, bold)| MenuItem::item(label, None, None, bold, MenuCmd::Language(hkl)))
            .collect();
        let anchor = self.bars[i].part_on_screen(BarHit::Lang);
        self.toggle_menu(i, MenuOf::Lang, items, anchor, flyout::MENU_W);
    }

    /// Right click on the dock itself, at (`x`, `y`) in bar `i` (client px).
    /// Islet's own commands are here as well as on the tray icon, so the
    /// icon can be hidden without losing Settings, Pause, Restart and Quit.
    pub(super) fn dock_menu(&mut self, i: usize, x: i32, y: i32) {
        let hides = self.cfg.hiding() != BarHide::Off;
        let update = matches!(crate::update::status(), crate::update::Status::Ready(_));
        let items = dock_lines(super::paused(), hides, super::enabled(), update)
            .into_iter()
            .map(|l| MenuItem::item(tr(l.label()).into(), l.glyph(), None, l == DockLine::Update, l.cmd()))
            .collect();
        let b = &self.bars[i];
        let anchor = geometry::pointer_anchor(b.on_screen(), b.rect.left + x, b.rect.top + y, b.side.is_vertical());
        self.toggle_menu(i, MenuOf::Dock, items, Some(anchor), flyout::MENU_W);
    }

   /// Right click on a tray icon whose app can't be reached for its own menu.
    pub(super) fn silent_menu(&mut self, i: usize, icon: &Icon, anchor: Option<RectI>) {
        let open = MenuItem::item(tr("Open").into(), Some(GLYPH_OPEN), None, false, MenuCmd::Start(icon.exe.clone()));
        self.toggle_menu(i, MenuOf::Tray(icon.id), vec![open], anchor, flyout::MENU_W);
    }

    /// Opens a glass menu beside `anchor`, or closes it when it's already
    /// open (or only just closed).
    fn toggle_menu(&mut self, i: usize, of: MenuOf, items: Vec<MenuItem>, anchor: Option<RectI>, width: f32) {
        let Some(anchor) = anchor else { return };
        let kind = FlyoutKind::Menu(of);
        if let Some(f) = self.flyout.as_ref().filter(|f| f.flyout.kind == kind) {
            let same = f.bar == i;
            self.close_flyout();
            if same {
                return;
            }
        }
        let last = self.last_close.as_ref().filter(|(_, b, _)| *b == i).map(|(k, _, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let kinds: Vec<MenuRowKind> = items.iter().map(|it| it.kind).collect();
        let (_, size) = flyout::menu_layout(&kinds, width);
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let open = OpenFlyout {
                    flyout: f,
                    bar: i,
                    anchor,
                    rows: Vec::new(),
                    items,
                    menu_width: width,
                    hover: None,
                    tracking: false,
                    tray: Vec::new(),
                    start: None,
                    start_hover: None,
                };
                self.draw_menu(&open);
                open.flyout.show();
                self.replace_flyout(open);
            }
            Err(e) => log::debug(&format!("taskbar menu failed: {e}")),
        }
    }

    fn draw_menu(&self, f: &OpenFlyout) {
        let kinds: Vec<MenuRowKind> = f.items.iter().map(|it| it.kind).collect();
        let (rows, _) = flyout::menu_layout(&kinds, f.menu_width);
        let theme = &self.theme;
        let res = f.flyout.draw(&self.dev, &self.text, theme, |p| {
            for (r, it) in rows.iter().zip(&f.items) {
                match it.kind {
                    MenuRowKind::Header => {
                        let st = TextStyle { size: HEADER_TEXT, weight: 600, color: theme.subtext, align: Align::Left, ..TextStyle::default() };
                        p.text(&it.label, RectF { x: r.x + ROW_INDENT, y: r.y + 3.0, w: r.w - 2.0 * ROW_INDENT, h: r.h - 3.0 }, &st);
                    }
                    MenuRowKind::Separator => {
                        let line = RectF { x: r.x + ROW_INDENT, y: r.y + (r.h - 1.0) / 2.0, w: r.w - 2.0 * ROW_INDENT, h: 1.0 };
                        p.round_rect(line, 0.0, Rgba(theme.text.0, theme.text.1, theme.text.2, SEP_ALPHA));
                    }
                    MenuRowKind::Item => {
                        let lead = RectF { x: r.x + ROW_INDENT, y: r.y + (r.h - MENU_ICON) / 2.0, w: MENU_ICON, h: MENU_ICON };
                        if let Some(bmp) = &it.icon {
                            p.crisp_image(bmp, lead);
                        } else if let Some(g) = it.glyph {
                            p.icon(g, lead, MENU_GLYPH, theme.text);
                        }
                        let st = TextStyle { size: ROW_TEXT, weight: if it.bold { 600 } else { 400 }, color: theme.text, align: Align::Left, ..TextStyle::default() };
                        let tx = lead.x + MENU_ICON + MENU_GAP;
                        p.text(&it.label, RectF { x: tx, w: r.x + r.w - tx - ROW_INDENT, ..*r }, &st);
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar menu draw failed: {e}"));
        }
    }

    /// Saves one of the dock's settings; the change arrives with the config.
    pub(super) fn save(&self, key: &str, value: &str) {
        if let Err(e) = save_key("taskbar", key, value) {
            log::debug(&format!("taskbar: {e}"));
        }
    }

    /// Does what a menu line says.
    fn run_menu(&mut self, i: usize, cmd: MenuCmd) {
        let groups = self.bar_groups(i);
        let find = |key: &str| groups.iter().position(|g| g.key == key);
        match cmd {
            MenuCmd::TogglePin(key) => {
                if let Some(g) = find(&key) {
                    self.toggle_pin(&groups[g]);
                }
            }
            MenuCmd::CloseAll(key) => {
                if let Some(g) = find(&key) {
                    groups[g].windows.iter().for_each(|w| winwatch::close(*w));
                }
            }
            MenuCmd::EndTask(key) => {
                if let Some(g) = find(&key) {
                    self.end_task(&groups[g]);
                    self.sweep_tray_soon(self.bars[i].hwnd);
                }
            }
            MenuCmd::Launch(key) => {
                if let Some(g) = find(&key) {
                    self.launch_group(&groups[g]);
                }
            }
            MenuCmd::Jump(action) => {
                jumplist::launch_item(&action);
            }
            MenuCmd::Open(key) => {
                if let Some(g) = find(&key) {
                    self.click_task(i, g, false);
                }
            }
            MenuCmd::Run(c) => self.tx.send(AppEvent::Run(c)),
            MenuCmd::Start(exe) => crate::controls::system::open(&exe),
            MenuCmd::SetAutohide(on) => self.save("autohide", if on { "true" } else { "false" }),
            MenuCmd::Language(hkl) => {
                lang::switch_to(self.lang_target, hkl);
                // The app takes it a moment later; the label follows then.
                unsafe {
                    SetTimer(Some(self.bars[i].hwnd), TIMER_LANG, LANG_MS, None);
                }
            }
        }
    }

    /// Ends the app's programs; Explorer's windows are only closed. A Store
    /// app's frame belongs to ApplicationFrameHost, so its process is the
    /// one running the frame's CoreWindow (`winwatch::process_of`); when that
    /// can't be found the window is closed, never the shared host killed.
    fn end_task(&self, g: &Group) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::GetCurrentProcessId;
        let running: Vec<(u32, String, isize)> = g
            .windows
            .iter()
            .map(|&h| {
                let (pid, exe) = winwatch::process_of(HWND(h as *mut _));
                (pid, exe, h)
            })
            .collect();
        let pids: Vec<(u32, &str)> = running.iter().map(|(p, e, _)| (*p, e.as_str())).collect();
        let ending = to_end(&pids, unsafe { GetCurrentProcessId() });
        for (pid, exe, h) in &running {
            if !ending.contains(pid) {
                if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
                    log::debug("taskbar: end task: the app behind a Store window wasn't found; closing it instead");
                }
                winwatch::close(*h);
            }
        }
        ending.into_iter().for_each(end_program);
    }

    fn toggle_pin(&mut self, g: &Group) {
        let list = self.cfg.pinned.clone().unwrap_or_default();
        let unpinned = g.pin.and_then(|slot| list.get(slot).cloned());
        let new = match g.pin {
            Some(slot) => pins::pinned_without(&list, slot),
            None => match self.launch_entry(g) {
                Some(e) => pins::pinned_with(&list, &e),
                None => return,
            },
        };
        self.set_pinned(new);
        // Off Windows' own taskbar too, or Start still offers to unpin it (#38).
        if let Some(entry) = unpinned {
            let done = pins::unpin_from_windows(&entry);
            log::debug(&format!("taskbar: unpinned in Windows too: {done}"));
        }
    }

    /// Saves the pins and shows them at once (the config reload that
    /// follows then changes nothing).
    pub(super) fn set_pinned(&mut self, list: Vec<String>) {
        if let Err(e) = save_key("taskbar", "pinned", &toml_array(&list)) {
            log::debug(&format!("taskbar: {e}"));
            return;
        }
        self.cfg.pinned = Some(list);
        self.load_pins();
        self.redraw_all();
    }

    fn group_windows(&self, key: &str) -> Vec<isize> {
        self.tasks.groups().iter().find(|g| g.key == key).map(|g| g.windows.iter().take(MAX_ROWS).copied().collect()).unwrap_or_default()
    }

    /// A click on an app with several windows: opens its list, or closes it
    /// when it's already open (or only just closed).
    fn toggle_windows_flyout(&mut self, i: usize, key: &str, anchor: RectI) {
        let kind = FlyoutKind::Windows(key.to_string());
        if let Some(f) = self.flyout.as_ref().filter(|f| f.flyout.kind == kind) {
            let same = f.bar == i;
            self.close_flyout();
            if same {
                return;
            }
        }
        let last = self.last_close.as_ref().filter(|(_, b, _)| *b == i).map(|(k, _, t)| (k, *t));
        if flyout::should_reopen(last, &kind, now_ms()) {
            self.show_windows_flyout(i, key, anchor);
        }
    }

    /// Opens (or replaces) the windows list of app `key`.
    fn show_windows_flyout(&mut self, i: usize, key: &str, anchor: RectI) {
        let rows = self.group_windows(key);
        if rows.is_empty() {
            self.close_flyout();
            return;
        }
        let size = (flyout::LIST_W, flyout::list_height(rows.len()));
        let kind = FlyoutKind::Windows(key.to_string());
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let open = OpenFlyout { flyout: f, bar: i, anchor, rows, items: Vec::new(), menu_width: flyout::MENU_W, hover: None, tracking: false, tray: Vec::new(), start: None, start_hover: None };
                self.draw_windows_flyout(&open);
                open.flyout.show();
                self.replace_flyout(open);
            }
            Err(e) => log::debug(&format!("taskbar flyout failed: {e}")),
        }
    }

    fn draw_windows_flyout(&self, f: &OpenFlyout) {
        let rows = flyout::row_rects(f.rows.len(), flyout::LIST_W);
        let active = self.tasks.active();
        let items: Vec<(String, bool)> =
            f.rows.iter().map(|h| (self.tasks.window(*h).map(|w| w.title.clone()).unwrap_or_default(), Some(*h) == active)).collect();
        let theme = &self.theme;
        let res = f.flyout.draw(&self.dev, &self.text, theme, |p| {
            for (r, (title, front)) in rows.iter().zip(&items) {
                let st = TextStyle {
                    size: ROW_TEXT,
                    weight: if *front { 600 } else { 400 },
                    color: theme.text,
                    align: Align::Left,
                    ..TextStyle::default()
                };
                let text = RectF { x: r.x + ROW_INDENT, w: r.w - ROW_INDENT - flyout::CLOSE_W, ..*r };
                p.text(if title.is_empty() { tr("Untitled window") } else { title }, text, &st);
                let close = RectF { x: r.x + r.w - flyout::CLOSE_W, w: flyout::CLOSE_W, ..*r };
                p.icon(GLYPH_CLOSE, close, CLOSE_SIZE, theme.subtext);
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar flyout draw failed: {e}"));
        }
    }

    /// The tip of app button `g`: its window's title, or how many it has.
    pub(super) fn task_tip(&self, i: usize, g: usize) -> String {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return String::new() };
        let name = self.group_name(&group);
        match group.windows.as_slice() {
            [] => name,
            [one] => self.tasks.window(*one).map(|w| w.title.clone()).filter(|t| !t.is_empty()).unwrap_or(name),
            many => trf("{} — {} windows", &[&name, &many.len()]),
        }
    }

    /// Keeps an open windows list in step with the app's windows.
    pub(super) fn refresh_flyout(&mut self) {
        let Some(f) = &self.flyout else { return };
        let FlyoutKind::Windows(key) = &f.flyout.kind else { return };
        let rows = self.group_windows(key);
        if rows == f.rows {
            self.draw_windows_flyout(f);
        } else if rows.len() < 2 {
            // Nothing left to choose between.
            self.close_flyout();
        } else {
            let (i, anchor, key) = (f.bar, f.anchor, key.clone());
            self.show_windows_flyout(i, &key, anchor);
        }
    }

    /// Puts `open` up in place of any flyout showing (which fades away).
    pub(super) fn replace_flyout(&mut self, open: OpenFlyout) {
        let new_hwnd = open.flyout.hwnd;
        if let Some(old) = self.flyout.replace(open) {
            log::debug(&format!(
                "startdiag: t={}ms replace_flyout old={:?} new={:?} fading={} {}",
                flyout::diag_tick(),
                old.flyout.hwnd.0,
                new_hwnd.0,
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
            self.fade(old.flyout);
        }
    }

    /// Closes the flyout, remembering it so a click on its button right
    /// after doesn't reopen it.
    pub(super) fn close_flyout(&mut self) {
        if let Some(f) = self.flyout.take() {
            let hwnd = f.flyout.hwnd;
            log::debug(&format!(
                "startdiag: t={}ms close_flyout.enter hwnd={:?} kind={:?} fading={} {}",
                flyout::diag_tick(),
                hwnd.0,
                f.flyout.kind,
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
            let was_tray = f.is_overflow();
            let bar = f.bar;
            self.last_close = Some((f.flyout.kind.clone(), bar, now_ms()));
            self.fade(f.flyout);
            // The "^" points back into the screen.
            if was_tray && bar < self.bars.len() {
                self.redraw(bar);
            }
            log::debug(&format!(
                "startdiag: t={}ms close_flyout.exit hwnd={:?} fading={} {}",
                flyout::diag_tick(),
                hwnd.0,
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
        }
    }

    /// Lets a closed flyout shrink and fade before its window goes.
    fn fade(&mut self, f: Flyout) {
        f.fade_out();
        self.fading.push(f);
        if let Some(b) = self.bars.first() {
            let ms = flyout::fade_ms(super::pace());
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_FADE, ms, None);
            }
        }
    }

    /// The fade is over: the closed flyouts' windows go.
    pub(super) fn drop_faded(&mut self) {
        if !self.fading.is_empty() {
            log::debug(&format!(
                "startdiag: t={}ms drop_faded count={} {}",
                flyout::diag_tick(),
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
        }
        self.fading.clear();
        if let Some(b) = self.bars.first() {
            unsafe {
                let _ = KillTimer(Some(b.hwnd), TIMER_FADE);
            }
        }
    }
    pub(super) fn toggle_start_active(&mut self) {
        let i = self.main_bar().unwrap_or(0);
        if i < self.bars.len() {
            self.toggle_start_with_debounce(i, false);
        }
    }

    pub(super) fn toggle_start(&mut self, i: usize) {
        self.toggle_start_with_debounce(i, true);
    }

    /// The dock's search button: Start, ready to search.
    pub(super) fn toggle_search(&mut self, i: usize) {
        self.toggle_start_as(i, true, true);
    }

    fn toggle_start_with_debounce(&mut self, i: usize, debounce: bool) {
        self.toggle_start_as(i, debounce, false);
    }

    fn toggle_start_as(&mut self, i: usize, mut debounce: bool, search: bool) {
        let cur = self.flyout.as_ref().map(|f| (f.flyout.hwnd.0, &f.flyout.kind, f.bar));
        log::debug(&format!(
            "startdiag: t={}ms toggle_start bar={i} debounce={debounce} current_flyout={cur:?} fading={} {}",
            flyout::diag_tick(),
            self.fading.len(),
            flyout::diag_fg_summary()
        ));
        let kind = FlyoutKind::Start;
        if let Some(f) = self.flyout.as_ref().filter(|f| f.flyout.kind == kind) {
            let same = f.bar == i && f.start.as_ref().is_some_and(|s| s.search_first == search);
            self.close_flyout();
            if same {
                return;
            }
            // From one to the other: that isn't the same click twice.
            debounce = false;
        }
        let last = self.last_close.as_ref().filter(|(_, b, _)| *b == i).map(|(k, _, t)| (k, *t));
        if !flyout::should_reopen_for(last, &kind, now_ms(), debounce) {
            log::debug(&format!(
                "startdiag: t={}ms toggle_start suppressed_by_should_reopen {}",
                flyout::diag_tick(),
                flyout::diag_fg_summary()
            ));
            return;
        }
        let anchor = self.bars[i].part_on_screen(if search { BarHit::Search } else { BarHit::Start }).unwrap_or_else(|| {
            let a = self.bars[i].area;
            RectI { left: a.left, top: a.top, right: (a.left + 48).min(a.right), bottom: a.bottom }
        });
        if let Ok(f) = Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, (startmenu::WIDTH, startmenu::HEIGHT)) {
            let pinned_list = match self.cfg.pinned.as_deref() {
                Some(list) if !list.is_empty() => list.to_vec(),
                _ => pins::import_windows_pins(),
            };
            let state = StartState::new(&pinned_list, search);
            let open = OpenFlyout::start_menu(f, i, anchor, state);
            self.replace_flyout(open);
            self.draw_start_flyout();
            if let Some(open) = self.flyout.as_mut() {
                if let Some(s) = open.start.as_mut() {
                    s.start_entrance();
                    s.start_frames(open.flyout.hwnd.0 as isize);
                }
                open.flyout.show();
            }
            self.front = winwatch::foreground();
            if flyout::retire_fading_start(&mut self.fading, |f| &f.kind)
                && let Some(b) = self.bars.first()
            {
                unsafe {
                    let _ = KillTimer(Some(b.hwnd), TIMER_FADE);
                }
            }
        }
    }

    /// Takes the icons that are ready, and asks for those further down while
    /// nothing moves. They are read on another thread (`IconLoader`).
    fn warm_start_icons(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let px = icons::native_icon_px(startmenu::ICON, f.flyout.scale());
        let Some(s) = f.start.as_mut() else { return };
        for _ in 0..startmenu::ICONS_A_FRAME {
            let Some(got) = s.icons.take() else { break };
            if s.shows(&got.key) {
                s.mark_dirty();
            }
            self.icons.put(&self.dev, got);
        }
        if s.is_scrolling() || s.is_entrance_animating() || s.icons.busy() {
            return;
        }
        let mut asked = 0;
        while asked < startmenu::ICONS_A_FRAME {
            let Some((key, target)) = s.next_warm_target() else { break };
            if !target.is_empty() && !self.icons.contains(&key, px) {
                s.icons.ask(&key, &target, px);
                asked += 1;
            }
        }
    }

    fn draw_start_flyout(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let px = icons::native_icon_px(startmenu::ICON, f.flyout.scale());
        let Some(state) = f.start.as_mut() else { return };
        // An icon not read yet is asked for; the menu is drawn again with it.
        let mut wanted = Vec::new();
        let (layout, apps) = state.layout_and_apps();
        let bitmaps: Vec<Option<ID2D1Bitmap1>> = layout
            .tiles
            .iter()
            .map(|&(idx, _)| {
                let a = apps.get(idx).filter(|a| !a.target.is_empty())?;
                if !self.icons.contains(&a.key, px) {
                    wanted.push((a.key.clone(), a.target.clone()));
                }
                self.icons.peek(&a.key, px)
            })
            .collect();
        let mut found = HashMap::new();
        if let Some((finder, view)) = state.finding() {
            for (item, key, source) in finder.icons(view) {
                match self.icons.peek(&key, px) {
                    Some(b) => _ = found.insert(item, b),
                    None if !self.icons.contains(&key, px) => wanted.push((key, source)),
                    None => {}
                }
            }
        }
        for (key, target) in wanted {
            state.icons.ask(&key, &target, px);
        }
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| {
            startmenu::paint(p, state, &bitmaps, &found, &self.theme);
        }) {
            log::debug(&format!("taskbar start flyout draw failed: {e}"));
        }
    }

    /// Does what was chosen among what was found.
    fn found_chosen(&mut self, chosen: Option<Chosen>) {
        let hwnd = self.flyout.as_ref().map(|f| f.flyout.hwnd).unwrap_or_default();
        match chosen {
            None => {}
            Some(Chosen::Redraw) => self.draw_start_flyout(),
            Some(Chosen::Power(action)) => {
                // The same question as for the button at the bottom.
                let ran = self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(|s| s.click_power(action));
                if ran {
                    self.close_flyout();
                } else {
                    self.draw_start_flyout();
                }
            }
            Some(Chosen::Open(found)) => {
                unsafe {
                    // What opens may come to the front.
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                }
                startsearch::perform(&found, None, hwnd);
                self.close_flyout();
            }
            Some(Chosen::With(found, act)) => {
                startsearch::perform(&found, Some(act), hwnd);
                self.close_flyout();
            }
        }
    }

    fn on_start_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            msg if msg == startmenu::WM_START_TICK => {
                self.warm_start_icons();
                let redraw = self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(StartState::tick);
                if redraw {
                    self.draw_start_flyout();
                }
            }
            WM_MOUSEMOVE => {
    let f = self.flyout.as_mut()?;
    let (px, py) = point(lp);
    let (x, y) = f.flyout.to_dip(px, py);
    if f.start.as_ref().is_some_and(StartState::is_dragging_scroll) {
        if let Some(s) = f.start.as_mut() {
            s.drag_scroll(y);
        }
        return Some(LRESULT(0));
    }
    let found = f.start.as_mut().and_then(|s| s.hit(x, y)).map(|(h, _)| h);
    if !f.tracking {
        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
        f.tracking = true;
    }
    if let Some(s) = f.start.as_mut() {
        s.point_at(x, y);
        s.set_hover(found);
    }
}
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                if let Some(s) = f.start.as_mut() {
                    s.clear_hover();
                }
            }
            WM_LBUTTONDOWN => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let hit = f.start.as_mut().and_then(|s| s.hit(x, y)).map(|(h, _)| h);
                if let Some(s) = f.start.as_mut() {
    s.set_pressed(hit, x, y);
}
                self.draw_start_flyout();
            }
           WM_MOUSEWHEEL => {
    let delta = (wp.0 >> 16) as u16 as i16;
    if let Some(s) = self.flyout.as_mut().and_then(|f| f.start.as_mut()) {
        s.scroll_by_delta(delta);
    }
}
            WM_CHAR => {
                let code = wp.0 as u32;
                let state = self.flyout.as_mut().and_then(|f| Some((f.flyout.hwnd, f.start.as_mut()?)));
                let edited = match (code, state) {
                    // Ctrl+V, and Ctrl+Backspace.
                    (0x16, Some((h, s))) => crate::clipboard::watch::read_text(h).is_some_and(|t| s.paste(&t)),
                    (0x7F, Some((_, s))) => s.delete_word(),
                    _ => false,
                };
                if edited {
                    self.draw_start_flyout();
                } else if !matches!(code, 8 | 10 | 13 | 27)
                    && let Some(ch) = char::from_u32(code)
                    && self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(|s| s.push_char(ch))
                {
                    self.draw_start_flyout();
                }
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                if vk == VK_BACK.0 {
                    if self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(StartState::backspace) {
                        self.draw_start_flyout();
                    }
                } else if vk == VK_RETURN.0 && self.flyout.as_ref().and_then(|f| f.start.as_ref()).is_some_and(StartState::is_finding) {
                    let ctrl = unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0;
                    let chosen = self.flyout.as_mut().and_then(|f| f.start.as_mut()).and_then(|s| s.finding()?.0.enter(ctrl));
                    self.found_chosen(chosen);
                } else if vk == VK_TAB.0 && self.flyout.as_ref().and_then(|f| f.start.as_ref()).is_some_and(StartState::is_finding) {
                    let back = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
                    if let Some((f, _)) = self.flyout.as_mut().and_then(|f| f.start.as_mut()).and_then(StartState::finding) {
                        f.next_filter(back);
                    }
                    self.draw_start_flyout();
                } else if vk == VK_RETURN.0 {
                    let app = self.flyout.as_ref().and_then(|f| f.start.as_ref()).and_then(|s| s.app_at(s.selected));
                    if let Some(app) = app {
                        self.close_flyout();
                        app.launch();
                    }
                } else if vk == VK_TAB.0 {
                    if let Some(s) = self.flyout.as_mut().and_then(|f| f.start.as_mut()) {
                        s.toggle_tab();
                    }
                    self.draw_start_flyout();
                } else {
                    let step = match vk {
                        k if k == VK_LEFT.0 => Some(-1),
                        k if k == VK_RIGHT.0 => Some(1),
                        k if k == VK_UP.0 => Some(-(startmenu::COLS as isize)),
                        k if k == VK_DOWN.0 => Some(startmenu::COLS as isize),
                        _ => None,
                    };
                    if let Some(delta) = step
                        && self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(|s| s.move_selection(delta))
                    {
                        self.draw_start_flyout();
                    }
                }
            }
            WM_LBUTTONUP => {
                let hit = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    if let Some(s) = f.start.as_mut() {
                        s.release_pressed();
                    }
                    f.start.as_mut().and_then(|s| s.hit(x, y)).map(|(h, _)| h)
                };
                match hit {
                    Some(StartHit::Settings) => {
    self.close_flyout();
    startmenu::open_settings();
}
Some(StartHit::Scrollbar) => {}
                    Some(StartHit::Search) => {
                        self.draw_start_flyout();
                    }
                    Some(StartHit::ClearSearch) => {
                        if self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(StartState::clear_query) {
                            self.draw_start_flyout();
                        }
                    }
                    Some(StartHit::ToggleTab) => {
                        if let Some(s) = self.flyout.as_mut().and_then(|f| f.start.as_mut()) {
                            s.toggle_tab();
                        }
                        self.draw_start_flyout();
                    }
                    Some(StartHit::Find(hit)) => {
                        let chosen = self.flyout.as_mut().and_then(|f| f.start.as_mut()).and_then(|s| s.finding()?.0.click(hit));
                        self.found_chosen(chosen);
                    }
                    Some(StartHit::App(idx)) => {
                        let app = self.flyout.as_ref().and_then(|f| f.start.as_ref()).and_then(|s| s.app_at(idx));
                        if let Some(app) = app {
                            self.close_flyout();
                            app.launch();
                        }
                    }
                    Some(StartHit::Power(action)) => {
                        let ran = self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(|s| s.click_power(action));
                        if ran {
                            self.close_flyout();
                        } else {
                            self.draw_start_flyout();
                        }
                    }
                    _ => {
                        let cleared = self.flyout.as_mut().and_then(|f| f.start.as_mut()).is_some_and(|s| s.confirm_power.take().is_some());
                        if cleared {
                            self.draw_start_flyout();
                        }
                    }
                }
            }
            WM_CLOSE => self.on_flyout_left(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// Messages for the open flyout's window.
    pub(super) fn on_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.flyout.as_ref().is_some_and(OpenFlyout::is_start) {
            return self.on_start_flyout(msg, wp, lp);
        }
        let overflow = self.flyout.as_ref().is_some_and(OpenFlyout::is_overflow);
        let icon_at = |f: &OpenFlyout| {
            let (px, py) = point(lp);
            let (x, y) = f.flyout.to_dip(px, py);
            match f.hit(x, y) {
                Some((RowHit::Open(k), _)) => Some(k),
                _ => None,
            }
        };
        match msg {
            WM_LBUTTONDOWN if overflow => {
                let icon = self.flyout.as_ref().and_then(icon_at);
                self.flyout_press(icon, point(lp));
            }
            WM_MOUSEMOVE if overflow && wp.0 & MK_LBUTTON.0 as usize != 0 && self.flyout_press.is_some() => {
                let f = self.flyout.as_ref()?;
                let (hwnd, over) = (f.flyout.hwnd, icon_at(f));
                self.flyout_drag(hwnd, point(lp), over);
            }
            // The end of a drag isn't a click.
            WM_LBUTTONUP if overflow && self.flyout_release() => {}
            WM_CAPTURECHANGED if overflow => {
                self.flyout_release();
            }
            WM_MOUSEMOVE => {
                self.flyout_press = None;
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let found = f.hit(x, y);
                let hit = found.map(|(h, _)| h);
                if !f.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    f.tracking = true;
                }
                if hit != f.hover {
                    f.hover = hit;
                    f.flyout.show_hover(found.map(|(_, r)| r), &self.theme);
                }
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                if f.hover.take().is_some() {
                    f.flyout.show_hover(None, &self.theme);
                }
            }
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP if self.flyout.as_ref().is_some_and(OpenFlyout::is_overflow) => {
                self.overflow_click(msg, lp);
            }
            WM_LBUTTONUP => {
                let f = self.flyout.as_ref()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let hit = f.hit(x, y).map(|(h, _)| h);
                if f.is_menu() {
                    if let Some(RowHit::Open(k)) = hit
                        && let Some(cmd) = f.items.get(k).and_then(|it| it.cmd.clone())
                    {
                        let bar = f.bar;
                        self.close_flyout();
                        self.run_menu(bar, cmd);
                    }
                    return Some(LRESULT(0));
                }
                match hit {
                    Some(RowHit::Open(r)) => {
                        // Activate first, while the flyout still holds the focus.
                        winwatch::activate(f.rows[r]);
                        self.close_flyout();
                    }
                    Some(RowHit::Close(r)) => winwatch::close(f.rows[r]),
                    None => {}
                }
            }
            WM_CLOSE => self.on_flyout_left(),
            WM_TIMER if wp.0 == TIMER_TRAY_MENU => self.on_tray_menu_timer(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// Owned lookup outcome for `HSHELL_GETMINRECT`, so any thread-local cache
/// borrow can be released before touching `SHELLHOOKINFO` or Win32 APIs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MinRectLookup {
    NoBars,
    NoGroup,
    NoRect { mon: String, part: BarHit },
    Found { mon: String, part: BarHit, rect: RectI },
}

/// Pure, reentrancy-safe snapshot of bar-0's task button geometry and window
/// group indices, allowing `HSHELL_GETMINRECT` to be serviced synchronously
/// even while `HOST` is mutably borrowed (`BUSY == true`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct MinRectCache {
    pub bar_hwnds: Vec<isize>,
    pub monitor_id: Option<String>,
    pub shown_tasks: usize,
    pub task_rects: Vec<Option<RectI>>,
    pub more_rect: Option<RectI>,
    pub window_groups: HashMap<isize, usize>,
}

impl MinRectCache {
    pub(super) fn contains_bar(&self, hwnd: isize) -> bool {
        self.bar_hwnds.contains(&hwnd)
    }

    pub(super) fn lookup(&self, hwnd: isize) -> MinRectLookup {
        let Some(mon) = self.monitor_id.as_deref() else {
            return MinRectLookup::NoBars;
        };
        let Some(&g) = self.window_groups.get(&hwnd) else {
            return MinRectLookup::NoGroup;
        };
        let part = if g < self.shown_tasks { BarHit::Task(g) } else { BarHit::More };
        let rect = match part {
            BarHit::Task(idx) => self.task_rects.get(idx).copied().flatten(),
            BarHit::More => self.more_rect,
            _ => None,
        };
        match rect {
            Some(rect) => MinRectLookup::Found { mon: mon.to_owned(), part, rect },
            None => MinRectLookup::NoRect { mon: mon.to_owned(), part },
        }
    }
}

/// Shared synchronous `HSHELL_GETMINRECT` handler used by both idle
/// (`Host::min_rect`) and `BUSY == true` (`MIN_RECTS` cache) paths.
pub(super) fn apply_min_rect(lp: isize, source: &str, lookup: impl FnOnce(isize) -> MinRectLookup) -> LRESULT {
    let t = unsafe { GetTickCount64() };
    let info = lp as *mut SHELLHOOKINFO;
    if info.is_null() {
        log::debug(&format!("restorediag: t={t}ms min_rect({source}) null SHELLHOOKINFO -> LRESULT(0)"));
        return LRESULT(0);
    }
    // SAFETY: for HSHELL_GETMINRECT, lParam is a SHELLHOOKINFO Windows
    // keeps alive for this synchronous call.
    let (raw_hwnd, in_rc) = unsafe { ((*info).hwnd, (*info).rc) };
    let hwnd = raw_hwnd.0 as isize;
    let (iconic, zoomed, style, exstyle) = unsafe {
        (
            IsIconic(raw_hwnd).as_bool(),
            IsZoomed(raw_hwnd).as_bool(),
            GetWindowLongPtrW(raw_hwnd, GWL_STYLE) as u32,
            GetWindowLongPtrW(raw_hwnd, GWL_EXSTYLE) as u32,
        )
    };
    match lookup(hwnd) {
        MinRectLookup::NoBars => {
            log::debug(&format!(
                "restorediag: t={t}ms min_rect({source}) hwnd=0x{:X} iconic={iconic} zoomed={zoomed} in_rc=({},{},{},{}) style=0x{style:08X} exstyle=0x{exstyle:08X} no bars -> LRESULT(0)",
                hwnd as usize, in_rc.left, in_rc.top, in_rc.right, in_rc.bottom
            ));
            LRESULT(0)
        }
        MinRectLookup::NoGroup => {
            log::debug(&format!(
                "restorediag: t={t}ms min_rect({source}) hwnd=0x{:X} iconic={iconic} zoomed={zoomed} in_rc=({},{},{},{}) style=0x{style:08X} exstyle=0x{exstyle:08X} no group -> LRESULT(0)",
                hwnd as usize, in_rc.left, in_rc.top, in_rc.right, in_rc.bottom
            ));
            LRESULT(0)
        }
        MinRectLookup::NoRect { mon, part } => {
            log::debug(&format!(
                "restorediag: t={t}ms min_rect({source}) hwnd=0x{:X} iconic={iconic} zoomed={zoomed} in_rc=({},{},{},{}) style=0x{style:08X} exstyle=0x{exstyle:08X} bar=0 mon={mon} part={part:?} no rect -> LRESULT(0)",
                hwnd as usize, in_rc.left, in_rc.top, in_rc.right, in_rc.bottom
            ));
            LRESULT(0)
        }
        MinRectLookup::Found { mon, part, rect: r } => {
            unsafe {
                (*info).rc = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            }
            log::debug(&format!(
                "restorediag: t={t}ms min_rect({source}) hwnd=0x{:X} iconic={iconic} zoomed={zoomed} in_rc=({},{},{},{}) style=0x{style:08X} exstyle=0x{exstyle:08X} bar=0 mon={mon} part={part:?} rc=({},{},{},{}) -> LRESULT(1)",
                hwnd as usize, in_rc.left, in_rc.top, in_rc.right, in_rc.bottom, r.left, r.top, r.right, r.bottom
            ));
            LRESULT(1)
        }
    }
}

impl Host {
    /// Captures bar-0 button screen rects and window group indices for
    /// synchronous `HSHELL_GETMINRECT` handling while `BUSY` is set.
    pub(super) fn build_min_rect_cache(&self) -> MinRectCache {
        let bar_hwnds = self.bars.iter().map(|b| b.hwnd.0 as isize).collect();
        let mut window_groups = HashMap::new();
        for (idx, g) in self.tasks.groups().iter().enumerate() {
            for &w in &g.windows {
                window_groups.entry(w).or_insert(idx);
            }
        }
        let Some(bar) = self.bars.first() else {
            return MinRectCache {
                bar_hwnds,
                monitor_id: None,
                shown_tasks: 0,
                task_rects: Vec::new(),
                more_rect: None,
                window_groups,
            };
        };
        let shown_tasks = bar.shown_tasks();
        let task_rects = (0..shown_tasks).map(|g| bar.part_on_screen(BarHit::Task(g))).collect();
        let more_rect = bar.part_on_screen(BarHit::More);
        MinRectCache {
            bar_hwnds,
            monitor_id: Some(bar.monitor.id.clone()),
            shown_tasks,
            task_rects,
            more_rect,
            window_groups,
        }
    }

    /// `HSHELL_GETMINRECT`: a window is minimising; it animates into its
    /// app's button on the first dock (or into "more").
    pub(super) fn min_rect(&self, lp: isize) -> LRESULT {
        apply_min_rect(lp, "live", |hwnd| {
            let Some(bar) = self.bars.first() else {
                return MinRectLookup::NoBars;
            };
            let Some(g) = self.tasks.group_of(hwnd) else {
                return MinRectLookup::NoGroup;
            };
            let part = if g < bar.shown_tasks() { BarHit::Task(g) } else { BarHit::More };
            match bar.part_on_screen(part) {
                Some(rect) => MinRectLookup::Found { mon: bar.monitor.id.clone(), part, rect },
                None => MinRectLookup::NoRect { mon: bar.monitor.id.clone(), part },
            }
        })
    }

    /// Whether `h` is one of our own windows (their activation isn't a
    /// window change for the dock).
    pub(super) fn is_ours(&self, h: isize) -> bool {
        self.bars.iter().any(|b| b.hwnd.0 as isize == h)
            || self.peek.iter().chain(&self.peek_out).any(|p| p.hwnd.0 as isize == h)
            || self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == h)
            || self.fading.iter().any(|f| f.hwnd.0 as isize == h)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_web_app_opens_as_itself_and_not_its_browser() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let win = |aumid: Option<&str>| TaskWindow { hwnd: 1, title: String::new(), aumid: aumid.map(String::from), exe: chrome.into() };
        assert_eq!(window_launch(&win(Some("Chrome._crx_abcdefghijklmnop"))), Some(r"shell:AppsFolder\Chrome._crx_abcdefghijklmnop".to_string()));
        assert_eq!(window_launch(&win(Some("Chrome"))), Some(chrome.to_string()));
        assert_eq!(window_launch(&win(None)), Some(chrome.to_string()));
    }

    use super::*;

    #[test]
    fn our_own_windows_take_the_icon_from_our_program() {
        let own = r"E:\app\islet.exe";
        let pkg = r"shell:AppsFolder\Islet!App".to_string();
        // Someone else's app: pin, then its app id, then its program.
        assert_eq!(
            icon_order(Some("pin".into()), Some(pkg.clone()), r"C:\x.exe", own, None, None),
            ["pin".to_string(), pkg.clone(), r"C:\x.exe".to_string()]
        );
        // Ours (any letter case): the program first.
        assert_eq!(icon_order(None, Some(pkg), r"e:\APP\Islet.exe", own, None, None)[0], r"e:\APP\Islet.exe");
    }

    #[test]
    fn a_window_icon_is_used_when_the_program_has_none_or_the_app_picked_its_own() {
        // (program has an icon, app names itself with an id, window's icon differs)
        assert!(uses_window_icon(false, false, false), "Avalonia apps (#49)");
        assert!(uses_window_icon(true, false, true), "a custom or web app icon (#63)");
        assert!(!uses_window_icon(true, false, false), "the program's own is sharper");
        assert!(!uses_window_icon(true, true, true), "packaged apps and browsers keep their id's icon");
    }

    #[test]
    fn a_custom_window_icon_comes_after_the_pin_and_before_the_program() {
        // As Windows' taskbar: a pinned app keeps its pin's icon (#63).
        let own = r"E:\app\islet.exe";
        let v = icon_order(Some("pin".into()), Some("entry".into()), r"C:\files.exe", own, None, Some("window:7:9".into()));
        assert_eq!(v, ["pin", "window:7:9", "entry", r"C:\files.exe"]);
        let v = icon_order(None, Some("entry".into()), r"C:\files.exe", own, None, Some("window:7:9".into()));
        assert_eq!(v[0], "window:7:9");
    }

    #[test]
    fn an_app_whose_program_has_no_icon_shows_its_windows_own() {
        // Avalonia apps set their icon on the window only (#49).
        let own = r"E:\app\islet.exe";
        let v = icon_order(Some("pin".into()), Some("entry".into()), r"C:\game.exe", own, Some("window:7".into()), None);
        assert_eq!(v, ["window:7", "pin", "entry", r"C:\game.exe"]);
    }

    #[test]
    fn an_apps_menu_offers_pinning_and_closing_what_is_open() {
        assert_eq!(task_lines(false, 0, false), [TaskLine::Pin]);
        assert_eq!(task_lines(true, 1, false), [TaskLine::Unpin, TaskLine::CloseOne]);
        assert_eq!(task_lines(false, 3, false), [TaskLine::Pin, TaskLine::CloseAll]);
        assert_eq!((TaskLine::Unpin.label(), TaskLine::CloseAll.label()), ("Unpin from taskbar", "Close all windows"));
    }

    #[test]
    fn end_task_is_offered_only_when_windows_offers_it_and_something_runs() {
        assert_eq!(task_lines(false, 1, true), [TaskLine::Pin, TaskLine::CloseOne, TaskLine::EndTask]);
        assert_eq!(task_lines(true, 0, true), [TaskLine::Unpin], "nothing running to end");
        assert_eq!(TaskLine::EndTask.label(), "End task");
    }

    #[test]
    fn the_dock_menu_opens_windows_task_manager_like_windows_taskbar_does() {
        let lines = dock_lines(false, true, true, false);
        assert_eq!(lines[0], DockLine::TaskManager);
        assert_eq!(DockLine::TaskManager.label(), "Task Manager");
        assert!(matches!(DockLine::TaskManager.cmd(), MenuCmd::Start(ref e) if e == "taskmgr.exe"));
        // A ready update still comes first.
        assert_eq!(dock_lines(false, true, true, true)[..2], [DockLine::Update, DockLine::TaskManager]);
    }

    #[test]
    fn the_dock_menu_keeps_islets_commands_for_a_hidden_tray_icon() {
        // No update ready, notch showing, auto-hide on, our bar replacing Windows'.
        assert_eq!(
            dock_lines(false, true, true, false),
            [
                DockLine::TaskManager,
                DockLine::Settings,
                DockLine::Pause(false),
                DockLine::Autohide(false),
                DockLine::WindowsTaskbar,
                DockLine::Restart,
                DockLine::Quit
            ]
        );
        // A ready update goes first; a paused notch offers to show again.
        let lines = dock_lines(true, false, false, true);
        assert_eq!(lines[0], DockLine::Update);
        assert!(lines.contains(&DockLine::Pause(true)));
        assert!(lines.contains(&DockLine::Autohide(true)));
        // Windows' taskbar is offered only while ours replaces it.
        assert!(!lines.contains(&DockLine::WindowsTaskbar));
        assert_eq!((DockLine::Pause(true).label(), DockLine::Pause(false).label()), ("Show notch", "Pause notch"));
        // Settings, Restart and Quit are always there, Restart and Quit last.
        assert_eq!(lines[lines.len() - 2..], [DockLine::Restart, DockLine::Quit]);
    }

    #[test]
    fn end_task_never_ends_islet_or_explorer_and_ends_each_program_once() {
        let running = [(10, "C:\\A\\app.exe"), (10, "C:\\A\\app.exe"), (11, "C:\\A\\app.exe"), (7, "C:\\Windows\\Explorer.EXE"), (5, "E:\\pp\\islet.exe")];
        assert_eq!(to_end(&running, 5), [10, 11]);
    }

    #[test]
    fn end_task_never_ends_the_shared_store_host_or_a_program_it_cannot_name() {
        let host = "C:\\Windows\\System32\\ApplicationFrameHost.exe";
        // A Store app resolved to its own process is ended; one whose app
        // wasn't found (still the host) is closed instead, as is an unnamed one.
        let running = [(20, "C:\\Program Files\\WindowsApps\\App\\app.exe"), (30, host), (31, host), (40, ""), (0, "C:\\A\\b.exe")];
        assert_eq!(to_end(&running, 5), [20]);
        assert_eq!(to_end(&[(30, host)], 5), Vec::<u32>::new());
        assert_eq!(to_end(&[(30, &host.to_uppercase())], 5), Vec::<u32>::new());
    }
}
