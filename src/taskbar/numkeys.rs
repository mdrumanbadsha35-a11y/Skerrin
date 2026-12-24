//! Win+1 to Win+9 for the dock's apps, in the dock's order (with Shift, a
//! new window). Windows' own taskbar keeps these keys even while hidden and
//! counts by its own order, so a low-level keyboard hook on its own thread
//! takes them first. Every other key passes straight through.

use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CAPITAL, VK_CONTROL, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, GetMessageW, GetWindowThreadProcessId, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WM_QUIT,
};

use crate::events::{WM_APP_CAPS_LOCK, WM_APP_NUMBER};
use crate::log;

/// Which modifier keys are down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub win: bool,
    pub shift: bool,
    pub other: bool,
}

/// The app (counted from 0) `vk` asks for, if the dock takes it: 1 to 9
/// with Win, alone or with Shift.
pub fn number(vk: u32, m: Mods) -> Option<usize> {
    let digit = vk.checked_sub(u32::from(b'1')).filter(|d| *d < 9)?;
    (m.win && !m.other).then_some(digit as usize)
}

/// The window told about a press (`WM_APP_NUMBER`).
static TARGET: AtomicIsize = AtomicIsize::new(0);
/// The overlay window told about physical Caps Lock releases (`WM_APP_CAPS_LOCK`),
/// or `0` when Caps Lock popups are disabled.
static CAPS_TARGET: AtomicIsize = AtomicIsize::new(0);
/// When a key went down last (`ticks_ms`); which one isn't noted.
static LAST_KEY: AtomicU64 = AtomicU64::new(0);

/// Whether somebody has typed within the last `ms`, as far as is known: only
/// while the hook runs.
pub fn typed_within(ms: u64) -> bool {
    let last = LAST_KEY.load(Ordering::Relaxed);
    last != 0 && crate::ui::glide::ticks_ms().saturating_sub(last) < ms
}

/// Sets or clears the window notified on physical Caps Lock key-up.
pub fn set_caps_lock_target(target: Option<HWND>) {
    CAPS_TARGET.store(target.map_or(0, |h| h.0 as isize), Ordering::Relaxed);
}

fn should_notify_caps_lock(enabled: bool, vk: u32, is_up: bool, injected: bool) -> bool {
    enabled && !injected && is_up && vk == u32::from(VK_CAPITAL.0)
}
/// Sentinel `WPARAM` posted on `WM_APP_NUMBER` when the user taps Win alone.
pub const WIN_START_SIGNAL: usize = usize::MAX;
/// A key Windows gives no meaning: pressed while a physical Win key is already
/// visible to Windows (e.g. `Shift+Win+1`), keeping Start from opening on release.
const VK_NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

thread_local! {
    /// Current interception state for `VK_LWIN` / `VK_RWIN` on the hook thread.
    static WIN_STATE: Cell<WinState> = const { Cell::new(WinState::Idle) };
    /// A non-Win key swallowed by the hook (e.g. `1..=9`), whose repeats and
    /// release are also swallowed.
    static HELD_KEY: Cell<u32> = const { Cell::new(0) };
}

#[link(name = "user32")]
unsafe extern "system" {
    fn LockWorkStation() -> i32;
}

/// The hook and its thread; dropping it gives the keys back to Windows.
pub struct NumberKeys {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl NumberKeys {
    pub fn start(target: HWND) -> Result<NumberKeys, String> {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new().name("number-keys".into()).spawn(move || run(&tx)).map_err(|e| format!("number keys: {e}"))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(NumberKeys { thread_id, handle: Some(handle) }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("number keys thread ended early".into()),
        }
    }

    /// Presses go to another window from now on.
    pub fn report_to(&self, target: HWND) {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
    }
}

impl Drop for NumberKeys {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run(ready: &Sender<Result<u32, String>>) {
    let mut msg = MSG::default();
    let id = unsafe {
        // Give the thread its message queue before anyone posts to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let hook = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(m.into()), 0)) };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(format!("number keys hook: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(id));
    log::debug(&format!("numkeys: hook installed tid={id}"));
    // Told on this thread, between keys: see `on_out_of_reach`.
    let watches = [EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND]
        .map(|e| unsafe { SetWinEventHook(e, e, None, Some(on_out_of_reach), 0, 0, WINEVENT_OUTOFCONTEXT) });
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
    unsafe {
        for w in watches.into_iter().filter(|w| !w.is_invalid()) {
            let _ = UnhookWinEvent(w);
        }
        let _ = UnhookWindowsHookEx(hook);
    }
    log::debug(&format!("numkeys: hook unhooked tid={id}"));
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 }
}

fn mods() -> Mods {
    Mods { win: down(VK_LWIN) || down(VK_RWIN), shift: down(VK_SHIFT), other: down(VK_CONTROL) || down(VK_MENU) }
}

fn press_nothing() {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_NOTHING, dwFlags: flags, ..Default::default() } },
    };
    unsafe {
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
    }
}

/// Builds the atomic 2-event sequence injected when lazily forwarding a native
/// Windows chord (e.g. `Win+D`, `Win+E`, `Win+X`, `Win+Left`, `Win+Shift+S`):
/// synthetic `win_vk` down followed immediately by the chord key down.
fn forward_chord_inputs(win_vk: u32, key_vk: u32, scan_code: u16, is_extended: bool) -> [INPUT; 2] {
    let key_flags = if is_extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
    [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(win_vk as u16), dwFlags: KEYEVENTF_EXTENDEDKEY, ..Default::default() },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(key_vk as u16), wScan: scan_code, dwFlags: key_flags, ..Default::default() },
            },
        },
    ]
}

fn forward_chord(win_vk: u32, key_vk: u32, scan_code: u16, is_extended: bool) -> bool {
    let inputs = forward_chord_inputs(win_vk, key_vk, scan_code, is_extended);
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent == inputs.len() as u32 {
        return true;
    }
    if sent == 1 {
        let release = [INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(win_vk as u16),
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        }];
        unsafe {
            SendInput(&release, size_of::<INPUT>() as i32);
        }
    }
    false
}

fn lock_workstation() {
    let _ = std::thread::Builder::new().name("lock-workstation".into()).spawn(|| unsafe {
        let _ = LockWorkStation();
    });
}

/// Lifecycle of a swallowed `VK_LWIN` / `VK_RWIN` key press.
///
/// By swallowing physical `Win` key-down and key-up on solo taps, Windows never
/// sees `VK_LWIN`/`VK_RWIN` at all and therefore cannot open its native Start
/// Menu. When a native chord key (e.g. `D`, `E`, `X`) is pressed while `Win` is
/// held, `[Win DOWN, key DOWN]` is lazily injected once and the remaining chord
/// (including physical `Win` key-up) passes natively through Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WinState {
    #[default]
    Idle,
    Held(u32),
    HeldWithShift(u32),
    Consumed(u32),
    Forwarded(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookAction {
    PassThrough,
    Swallow,
    ToggleStart,
    DockNumber { index: usize, shift: bool, needs_press_nothing: bool },
    LockWorkstation,
    ForwardChord { win_vk: u32, vk: u32, scan_code: u16, is_extended: bool },
}

fn is_win_key(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_shift_key(vk: u32) -> bool {
    vk == u32::from(VK_SHIFT.0) || vk == u32::from(VK_LSHIFT.0) || vk == u32::from(VK_RSHIFT.0)
}

fn step_hook(
    state: &mut WinState,
    held_key: &mut u32,
    vk: u32,
    scan_code: u16,
    is_up: bool,
    is_extended: bool,
    phys_mods: Mods,
) -> HookAction {
    // Self-heal if a Forwarded Win key was released on a secure desktop (UAC/lock).
    if matches!(*state, WinState::Forwarded(_)) && !phys_mods.win {
        *state = WinState::Idle;
    }

    // Swallowed non-Win keys (e.g. Win+1..9) have their repeats and key-up eaten.
    if *held_key != 0 && vk == *held_key {
        if is_up {
            *held_key = 0;
        }
        return HookAction::Swallow;
    }

    if is_win_key(vk) {
        if !is_up {
            return match *state {
                WinState::Idle => {
                    if phys_mods.shift || phys_mods.other {
                        HookAction::PassThrough
                    } else {
                        *state = WinState::Held(vk);
                        HookAction::Swallow
                    }
                }
                WinState::Held(_) | WinState::HeldWithShift(_) | WinState::Consumed(_) => HookAction::Swallow,
                WinState::Forwarded(_) => HookAction::PassThrough,
            };
        }
        return match *state {
            WinState::Idle => HookAction::PassThrough,
            WinState::Held(w) if w == vk => {
                *state = WinState::Idle;
                HookAction::ToggleStart
            }
            WinState::HeldWithShift(w) | WinState::Consumed(w) if w == vk => {
                *state = WinState::Idle;
                HookAction::Swallow
            }
            WinState::Held(_) | WinState::HeldWithShift(_) | WinState::Consumed(_) => HookAction::Swallow,
            WinState::Forwarded(w) => {
                if w == vk {
                    *state = WinState::Idle;
                }
                HookAction::PassThrough
            }
        };
    }

    if is_up {
        return HookAction::PassThrough;
    }

    match *state {
        WinState::Held(win_vk) | WinState::HeldWithShift(win_vk) | WinState::Consumed(win_vk) => {
            if is_shift_key(vk) {
                if matches!(*state, WinState::Held(_)) {
                    *state = WinState::HeldWithShift(win_vk);
                }
                return HookAction::PassThrough;
            }

            let eff_mods = Mods { win: true, shift: phys_mods.shift, other: phys_mods.other };
            if let Some(index) = number(vk, eff_mods) {
                *held_key = vk;
                *state = WinState::Consumed(win_vk);
                return HookAction::DockNumber { index, shift: eff_mods.shift, needs_press_nothing: false };
            }

            // Win+L: winlogon ignores LLKHF_INJECTED Win+L, so lock directly and
            // reset state immediately (the secure desktop eats the key-ups).
            if vk == u32::from(b'L') && !eff_mods.shift && !eff_mods.other {
                *state = WinState::Idle;
                return HookAction::LockWorkstation;
            }

            HookAction::ForwardChord { win_vk, vk, scan_code, is_extended }
        }
        WinState::Idle | WinState::Forwarded(_) => {
            if let Some(index) = number(vk, phys_mods) {
                *held_key = vk;
                return HookAction::DockNumber { index, shift: phys_mods.shift, needs_press_nothing: true };
            }
            HookAction::PassThrough
        }
    }
}

/// Forgets keys whose release may have gone where the hook can't see it. A
/// swallowed Win would otherwise count as held for ever, and the next letter
/// typed would become a Win shortcut with Win stuck down. Once Windows has
/// been told of Win (`Forwarded`) it knows itself when it is released.
fn forget_held(state: &mut WinState, held_key: &mut u32) {
    if !matches!(*state, WinState::Forwarded(_)) {
        *state = WinState::Idle;
    }
    *held_key = 0;
}

/// Whether the hook may miss keys from now on: on the desktop of an
/// administrator question or the lock screen, and while a program run as
/// administrator is in front.
fn keys_out_of_reach(event: u32, front_is_admin: impl FnOnce() -> bool) -> bool {
    event == EVENT_SYSTEM_DESKTOPSWITCH || (event == EVENT_SYSTEM_FOREGROUND && front_is_admin())
}

unsafe extern "system" fn on_out_of_reach(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, _object: i32, _child: i32, _thread: u32, _time: u32) {
    let (mut state, mut held) = (WIN_STATE.get(), HELD_KEY.get());
    if state == WinState::Idle && held == 0 {
        return;
    }
    let front_is_admin = || {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid != 0 && crate::taskmgr::sys::needs_admin(pid)
    };
    if keys_out_of_reach(event, front_is_admin) {
        forget_held(&mut state, &mut held);
        WIN_STATE.set(state);
        HELD_KEY.set(held);
    }
}

/// Updates `WinState` after attempting `SendInput` for a lazy chord forward.
/// Returns `true` if the physical chord key-down should be swallowed.
fn apply_forward_result(state: &mut WinState, win_vk: u32, forwarded: bool) -> bool {
    if forwarded {
        *state = WinState::Forwarded(win_vk);
        true
    } else {
        *state = WinState::Consumed(win_vk);
        false
    }
}

/// Runs for every key on the system: intercepts solo Win taps and Win+1..9.
unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to the key's KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let is_up = k.flags.0 & LLKHF_UP.0 != 0;
            if !is_up {
                LAST_KEY.store(crate::ui::glide::ticks_ms(), Ordering::Relaxed);
            }
            let caps_target = CAPS_TARGET.load(Ordering::Relaxed);
            if should_notify_caps_lock(caps_target != 0, k.vkCode, is_up, false) {
                unsafe {
                    let _ = PostMessageW(Some(HWND(caps_target as *mut _)), WM_APP_CAPS_LOCK, WPARAM(0), LPARAM(0));
                }
            }
            let is_extended = k.flags.0 & LLKHF_EXTENDED.0 != 0;
            let phys_mods = mods();

            let action = WIN_STATE.with(|s| {
                HELD_KEY.with(|h| {
                    let mut state = s.get();
                    let mut held = h.get();
                    let act = step_hook(&mut state, &mut held, k.vkCode, k.scanCode as u16, is_up, is_extended, phys_mods);
                    s.set(state);
                    h.set(held);
                    act
                })
            });

            match action {
                HookAction::PassThrough => {}
                HookAction::Swallow => return LRESULT(1),
                HookAction::ToggleStart => {
                    let target = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                    unsafe {
                        let _ = PostMessageW(Some(target), WM_APP_NUMBER, WPARAM(WIN_START_SIGNAL), LPARAM(0));
                    }
                    return LRESULT(1);
                }
                HookAction::DockNumber { index, shift, needs_press_nothing } => {
                    if needs_press_nothing {
                        press_nothing();
                    }
                    let target = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                    unsafe {
                        let _ = PostMessageW(Some(target), WM_APP_NUMBER, WPARAM(index), LPARAM(isize::from(shift)));
                    }
                    return LRESULT(1);
                }
                HookAction::LockWorkstation => {
                    lock_workstation();
                    return LRESULT(1);
                }
                HookAction::ForwardChord { win_vk, vk, scan_code, is_extended } => {
                    let forwarded = forward_chord(win_vk, vk, scan_code, is_extended);
                    let swallow = WIN_STATE.with(|s| {
                        let mut state = s.get();
                        let res = apply_forward_result(&mut state, win_vk, forwarded);
                        s.set(state);
                        res
                    });
                    if swallow {
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_win_and_a_digit_is_taken() {
        let win = Mods { win: true, ..Mods::default() };
        assert_eq!(number(u32::from(b'1'), win), Some(0));
        assert_eq!(number(u32::from(b'9'), win), Some(8));
        assert_eq!(number(u32::from(b'3'), Mods { shift: true, ..win }), Some(2));
        // Typing a digit, Win+0, Win+D and Win+Alt+1 are not ours.
        assert_eq!(number(u32::from(b'1'), Mods::default()), None);
        assert_eq!(number(u32::from(b'0'), win), None);
        assert_eq!(number(u32::from(b'D'), win), None);
        assert_eq!(number(u32::from(b'1'), Mods { other: true, ..win }), None);
    }

    #[test]
    fn solo_left_and_right_win_swallow_down_and_up_and_toggle_repeatedly() {
        for win_vk in [u32::from(VK_LWIN.0), u32::from(VK_RWIN.0)] {
            let mut state = WinState::Idle;
            let mut held = 0;
            let none = Mods::default();

            // Press #1 (open): down, auto-repeat down, up -> all swallowed, toggle on up.
            assert_eq!(step_hook(&mut state, &mut held, win_vk, 0x5B, false, true, none), HookAction::Swallow);
            assert_eq!(state, WinState::Held(win_vk));
            assert_eq!(step_hook(&mut state, &mut held, win_vk, 0x5B, false, true, none), HookAction::Swallow);
            assert_eq!(state, WinState::Held(win_vk));
            assert_eq!(step_hook(&mut state, &mut held, win_vk, 0x5B, true, true, none), HookAction::ToggleStart);
            assert_eq!(state, WinState::Idle);

            // Press #2 (close) and Press #3 (re-open): identical clean cycle.
            for _ in 0..2 {
                assert_eq!(step_hook(&mut state, &mut held, win_vk, 0x5B, false, true, none), HookAction::Swallow);
                assert_eq!(step_hook(&mut state, &mut held, win_vk, 0x5B, true, true, none), HookAction::ToggleStart);
                assert_eq!(state, WinState::Idle);
            }
        }
    }

    #[test]
    fn win_digits_and_win_shift_digits_stay_swallowed_without_toggling_start() {
        let lwin = u32::from(VK_LWIN.0);
        let lshift = u32::from(VK_LSHIFT.0);
        let mut state = WinState::Idle;
        let mut held = 0;
        let none = Mods::default();

        // Win+1 then Win+2 without releasing Win.
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
        assert_eq!(
            step_hook(&mut state, &mut held, u32::from(b'1'), 0x02, false, false, none),
            HookAction::DockNumber { index: 0, shift: false, needs_press_nothing: false }
        );
        assert_eq!(state, WinState::Consumed(lwin));
        assert_eq!(step_hook(&mut state, &mut held, u32::from(b'1'), 0x02, false, false, none), HookAction::Swallow);
        assert_eq!(step_hook(&mut state, &mut held, u32::from(b'1'), 0x02, true, false, none), HookAction::Swallow);
        assert_eq!(held, 0);
        assert_eq!(
            step_hook(&mut state, &mut held, u32::from(b'2'), 0x03, false, false, none),
            HookAction::DockNumber { index: 1, shift: false, needs_press_nothing: false }
        );
        assert_eq!(step_hook(&mut state, &mut held, u32::from(b'2'), 0x03, true, false, none), HookAction::Swallow);
        // Releasing Win is swallowed without toggling Start.
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, none), HookAction::Swallow);
        assert_eq!(state, WinState::Idle);

        // Win+Shift+3: Shift passes through; digit goes to dock with shift=true.
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
        assert_eq!(step_hook(&mut state, &mut held, lshift, 0x2A, false, false, none), HookAction::PassThrough);
        assert_eq!(state, WinState::HeldWithShift(lwin));
        let shift_mod = Mods { shift: true, ..none };
        assert_eq!(
            step_hook(&mut state, &mut held, u32::from(b'3'), 0x04, false, false, shift_mod),
            HookAction::DockNumber { index: 2, shift: true, needs_press_nothing: false }
        );
        assert_eq!(step_hook(&mut state, &mut held, u32::from(b'3'), 0x04, true, false, shift_mod), HookAction::Swallow);
        assert_eq!(step_hook(&mut state, &mut held, lshift, 0x2A, true, false, none), HookAction::PassThrough);
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, none), HookAction::Swallow);
        assert_eq!(state, WinState::Idle);
    }

    #[test]
    fn native_win_chords_forward_lazily_and_release_win_cleanly() {
        let lwin = u32::from(VK_LWIN.0);
        let none = Mods::default();
        let win_phys = Mods { win: true, ..none };

        for (chord_vk, scan, ext) in [(u32::from(b'D'), 0x20, false), (u32::from(b'E'), 0x12, false), (u32::from(b'X'), 0x2D, false), (0x25, 0x4B, true)] {
            let mut state = WinState::Idle;
            let mut held = 0;

            assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
            assert_eq!(
                step_hook(&mut state, &mut held, chord_vk, scan, false, ext, none),
                HookAction::ForwardChord { win_vk: lwin, vk: chord_vk, scan_code: scan, is_extended: ext }
            );
            assert!(apply_forward_result(&mut state, lwin, true));
            assert_eq!(state, WinState::Forwarded(lwin));

            // Subsequent key-up and physical Win key-up pass natively to Windows.
            assert_eq!(step_hook(&mut state, &mut held, chord_vk, scan, true, ext, win_phys), HookAction::PassThrough);
            assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, win_phys), HookAction::PassThrough);
            assert_eq!(state, WinState::Idle);
        }

        // Win+Shift+S: Shift passes through, then S triggers lazy Win forward.
        let mut state = WinState::Idle;
        let mut held = 0;
        let lshift = u32::from(VK_LSHIFT.0);
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
        assert_eq!(step_hook(&mut state, &mut held, lshift, 0x2A, false, false, none), HookAction::PassThrough);
        assert_eq!(
            step_hook(&mut state, &mut held, u32::from(b'S'), 0x1F, false, false, Mods { shift: true, ..none }),
            HookAction::ForwardChord { win_vk: lwin, vk: u32::from(b'S'), scan_code: 0x1F, is_extended: false }
        );
        assert!(apply_forward_result(&mut state, lwin, true));
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, Mods { win: true, shift: true, other: false }), HookAction::PassThrough);
        assert_eq!(state, WinState::Idle);
    }

    #[test]
    fn win_l_locks_directly_and_resets_state() {
        let lwin = u32::from(VK_LWIN.0);
        let mut state = WinState::Idle;
        let mut held = 0;
        let none = Mods::default();

        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
        assert_eq!(step_hook(&mut state, &mut held, u32::from(b'L'), 0x26, false, false, none), HookAction::LockWorkstation);
        // State is immediately Idle so unlocking from the secure desktop leaves no stale state.
        assert_eq!(state, WinState::Idle);
        assert_eq!(held, 0);
    }

    #[test]
    fn modifier_held_before_win_passes_straight_through() {
        let lwin = u32::from(VK_LWIN.0);
        let mut state = WinState::Idle;
        let mut held = 0;
        let ctrl = Mods { other: true, ..Mods::default() };

        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, ctrl), HookAction::PassThrough);
        assert_eq!(state, WinState::Idle);
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, ctrl), HookAction::PassThrough);
        assert_eq!(state, WinState::Idle);
    }

    #[test]
    fn failed_chord_forward_marks_consumed_so_win_never_sticks() {
        let lwin = u32::from(VK_LWIN.0);
        let mut state = WinState::Held(lwin);
        let mut held = 0;

        assert!(!apply_forward_result(&mut state, lwin, false));
        assert_eq!(state, WinState::Consumed(lwin));
        assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, Mods::default()), HookAction::Swallow);
        assert_eq!(state, WinState::Idle);
    }

    #[test]
    fn a_win_release_the_hook_missed_does_not_turn_typing_into_shortcuts() {
        let lwin = u32::from(VK_LWIN.0);
        let d = u32::from(b'D');
        let none = Mods::default();
        for lost in [WinState::Held(lwin), WinState::HeldWithShift(lwin), WinState::Consumed(lwin)] {
            let (mut state, mut held) = (lost, u32::from(b'1'));
            forget_held(&mut state, &mut held);
            assert_eq!((state, held), (WinState::Idle, 0));
            assert_eq!(step_hook(&mut state, &mut held, d, 0x20, false, false, none), HookAction::PassThrough);
            assert_eq!(step_hook(&mut state, &mut held, u32::from(b'1'), 0x02, false, false, none), HookAction::PassThrough);
            // And Win alone opens Start again.
            assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, false, true, none), HookAction::Swallow);
            assert_eq!(step_hook(&mut state, &mut held, lwin, 0x5B, true, true, none), HookAction::ToggleStart);
        }
        // Windows knows of this one: its release must still reach Windows.
        let (mut state, mut held) = (WinState::Forwarded(lwin), 0);
        forget_held(&mut state, &mut held);
        assert_eq!(state, WinState::Forwarded(lwin));
    }

    #[test]
    fn only_other_desktops_and_administrator_windows_are_out_of_reach() {
        assert!(keys_out_of_reach(EVENT_SYSTEM_DESKTOPSWITCH, || false));
        assert!(keys_out_of_reach(EVENT_SYSTEM_FOREGROUND, || true));
        // Win+1, then Win+2 with Win still down: an ordinary app came to the front.
        assert!(!keys_out_of_reach(EVENT_SYSTEM_FOREGROUND, || false));
    }

    #[test]
    fn forward_chord_inputs_preserve_extended_and_scan_code() {
        let inputs = forward_chord_inputs(u32::from(VK_RWIN.0), 0x25, 0x4B, true);
        unsafe {
            assert_eq!(inputs[0].r#type, INPUT_KEYBOARD);
            assert_eq!(inputs[0].Anonymous.ki.wVk, VK_RWIN);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);

            assert_eq!(inputs[1].r#type, INPUT_KEYBOARD);
            assert_eq!(inputs[1].Anonymous.ki.wVk, VIRTUAL_KEY(0x25));
            assert_eq!(inputs[1].Anonymous.ki.wScan, 0x4B);
            assert_eq!(inputs[1].Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
        }
    }

    #[test]
    fn caps_lock_notifies_only_on_physical_keyup_when_enabled() {
        let caps = u32::from(VK_CAPITAL.0);
        assert!(should_notify_caps_lock(true, caps, true, false));
        // Key-down, injected events, disabled target, or non-CapsLock keys must not notify.
        assert!(!should_notify_caps_lock(true, caps, false, false));
        assert!(!should_notify_caps_lock(true, caps, true, true));
        assert!(!should_notify_caps_lock(false, caps, true, false));
        assert!(!should_notify_caps_lock(true, u32::from(VK_LWIN.0), true, false));
        assert!(!should_notify_caps_lock(true, u32::from(b'R'), true, false));
    }

    #[test]
    fn caps_lock_passes_through_without_disturbing_win_state() {
        let caps = u32::from(VK_CAPITAL.0);
        let mut state = WinState::Idle;
        let mut held = 0;
        let none = Mods::default();

        assert_eq!(step_hook(&mut state, &mut held, caps, 0x3A, false, false, none), HookAction::PassThrough);
        assert_eq!(state, WinState::Idle);
        assert_eq!(step_hook(&mut state, &mut held, caps, 0x3A, true, false, none), HookAction::PassThrough);
        assert_eq!(state, WinState::Idle);
    }
}
