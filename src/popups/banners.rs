//! Keeps Windows' own notification banners away while the island shows the
//! same ones (`[notifications] only_here`).
//!
//! A banner is a window of Windows' shell experience host at a corner of the
//! screen. It is hidden as it comes, like the volume popup (`osd`): nothing in
//! Windows' settings changes, so once this app ends all is as before. The
//! notification itself stays in Windows' notification centre.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, HWINEVENTHOOK, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, SetWinEventHook, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_ListItemControlTypeId, UIA_SelectionItemPatternId, UnhookWinEvent,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    OBJID_WINDOW, SW_HIDE, ShowWindowAsync, WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

use crate::events::{AppEvent, EventSender};
use crate::ui::glide::ticks_ms;

const CLASS: PCWSTR = w!("Windows.UI.Core.CoreWindow");
const HOST: &str = "ShellExperienceHost.exe";
/// Larger than any banner (DIP). The notification centre, in a window of the
/// same class, takes the screen's whole height.
const MAX_W: i32 = 480;
const MAX_H: i32 = 560;

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// The hooks, and the process they watch.
    static HOOKS: Cell<Option<(u32, [HWINEVENTHOOK; 2])>> = const { Cell::new(None) };
    /// Sees a window appear in any process, which is rare. Windows starts the
    /// one with the banners when the first comes, often after us, and may
    /// start it anew: without this that first banner was shown.
    static COMING: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    /// Told that a banner came, so the island shows it without delay.
    static TELL: RefCell<Option<EventSender>> = const { RefCell::new(None) };
}

/// From now on banners are hidden, or no longer.
pub fn set(on: bool, tx: &EventSender) {
    if ON.replace(on) == on {
        return;
    }
    if on {
        TELL.set(Some(tx.clone()));
        watch_for_first();
        sweep();
    } else {
        unhook();
        if let Some(h) = COMING.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        TELL.set(None);
    }
}

fn watch_for_first() {
    let h = unsafe { SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_uncloaked), 0, 0, WINEVENT_OUTOFCONTEXT) };
    COMING.set((!h.is_invalid()).then_some(h));
}

fn unhook() {
    if let Some((_, hooks)) = HOOKS.take() {
        for h in hooks {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

/// Whether a window of that class is a banner: small, and not one the user
/// opened, which would be in front.
fn is_banner(w: i32, h: i32, dpi: u32, in_front: bool) -> bool {
    let dip = |v: i32| v * 96 / dpi.max(96) as i32;
    !in_front && w > 0 && h > 0 && dip(w) <= MAX_W && dip(h) <= MAX_H
}

/// A notification came: hides its banner if it is up already, and watches the
/// process that shows them.
pub fn sweep() {
    if !ON.get() {
        return;
    }
    let mut at = None;
    // There are a few dozen; the bound only guards against a loop.
    for _ in 0..256 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, CLASS, None) }) else { break };
        at = Some(h);
        if of_host(h) {
            hide_if_banner(h);
        }
    }
}

/// A list takes a moment to fold out and in.
const LIST_LOOKS: u32 = 20;
const LIST_LOOK: std::time::Duration = std::time::Duration::from_millis(60);
/// How long a banner takes to stand still, with room for a slow PC (0.5 s here).
const SETTLES_MS: u64 = 900;
/// When the last notification with buttons came (`ticks_ms`).
static CAME: AtomicU64 = AtomicU64::new(0);

/// A notification with buttons has just come.
pub fn came() {
    CAME.store(ticks_ms(), Ordering::Relaxed);
}

/// Presses the button `label` on the banner headed `title`: the only way to
/// some apps, Store apps of the older kind among them. A hidden banner has its
/// buttons too, but only while it would show, some seconds. False: it isn't
/// there any more. `pick` is chosen from its list before. Not on the UI thread.
pub fn press(title: &str, label: &str, pick: Option<&str>) -> bool {
    // Windows takes no press while its banner still slides in.
    let since = ticks_ms().saturating_sub(CAME.load(Ordering::Relaxed));
    std::thread::sleep(std::time::Duration::from_millis(SETTLES_MS.saturating_sub(since)));
    let mut at = None;
    for _ in 0..256 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, CLASS, None) }) else { return false };
        at = Some(h);
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let host = crate::taskmgr::sys::exe_path(pid).is_some_and(|p| p.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case(HOST)));
        match host.then(|| press_in(h, title.trim(), label, pick)) {
            Some(Ok(true)) => return true,
            Some(Err(e)) => crate::log::debug(&format!("a banner's button: {e}")),
            _ => {}
        }
    }
    false
}

fn press_in(h: HWND, title: &str, label: &str, pick: Option<&str>) -> windows::core::Result<bool> {
    unsafe {
        let ui: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let all = ui.ElementFromHandle(h)?.FindAll(TreeScope_Descendants, &ui.ControlViewCondition()?)?;
        let parts: Vec<IUIAutomationElement> = (0..all.Length()?).filter_map(|i| all.GetElement(i).ok()).collect();
        let kind = |e: &IUIAutomationElement, t| e.CurrentControlType().is_ok_and(|k| k == t);
        let named = |e: &IUIAutomationElement| (e.CurrentControlType().is_ok_and(|t| t == UIA_ButtonControlTypeId), e.CurrentName().map(|n| String::from_utf16_lossy(&n)).unwrap_or_default());
        let Some(i) = button_under(&parts.iter().map(named).collect::<Vec<_>>(), title, label) else { return Ok(false) };
        if let Some(pick) = pick {
            // Confirmed only with the right one chosen: the last list before the button.
            let Some(list) = parts[..i].iter().rev().find(|e| kind(e, UIA_ComboBoxControlTypeId)) else { return Ok(false) };
            if !choose(&ui, list, pick)? {
                return Ok(false);
            }
        }
        parts[i].GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()?;
        Ok(true)
    }
}

/// Chooses `pick` from a list that folds out; whether it is chosen now.
fn choose(ui: &IUIAutomation, list: &IUIAutomationElement, pick: &str) -> windows::core::Result<bool> {
    let items = || -> windows::core::Result<Vec<(String, IUIAutomationElement)>> {
        unsafe {
            let all = list.FindAll(TreeScope_Descendants, &ui.ControlViewCondition()?)?;
            let all = (0..all.Length()?).filter_map(|i| all.GetElement(i).ok());
            Ok(all.filter(|e| e.CurrentControlType().is_ok_and(|k| k == UIA_ListItemControlTypeId)).map(|e| (e.CurrentName().map(|n| String::from_utf16_lossy(&n)).unwrap_or_default().trim().to_string(), e)).collect())
        }
    };
    // Folded in, it has only the one that is chosen.
    let chosen = || Ok::<bool, windows::core::Error>(matches!(&items()?[..], [(name, _)] if name == pick));
    if chosen()? {
        return Ok(true);
    }
    let fold: IUIAutomationExpandCollapsePattern = unsafe { list.GetCurrentPatternAs(UIA_ExpandCollapsePatternId) }?;
    unsafe { fold.Expand() }?;
    let mut picked = false;
    for _ in 0..LIST_LOOKS {
        std::thread::sleep(LIST_LOOK);
        if !picked && let Some((_, e)) = items()?.iter().find(|(name, _)| name == pick) {
            unsafe { e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?.Select() }?;
            picked = true;
        } else if picked && chosen()? {
            return Ok(true);
        }
    }
    let _ = unsafe { fold.Collapse() };
    Ok(false)
}

/// The place of button `label` after the heading `title`, among parts that are
/// (whether a button, name). There may be another banner in the same window.
fn button_under(parts: &[(bool, String)], title: &str, label: &str) -> Option<usize> {
    if title.is_empty() || label.is_empty() {
        return None;
    }
    let head = parts.iter().position(|(button, name)| !button && name.trim() == title)?;
    (head + 1..parts.len()).find(|i| parts[*i].0 && parts[*i].1.trim() == label)
}

/// Whether the window belongs to the process with the banners, which is
/// watched from then on.
fn of_host(h: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if watched() == Some(pid) {
        return true;
    }
    let host = crate::taskmgr::sys::exe_path(pid).is_some_and(|p| p.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case(HOST)));
    if host {
        watch(pid);
    }
    host
}

fn watched() -> Option<u32> {
    let now = HOOKS.take();
    HOOKS.set(now);
    now.map(|(pid, _)| pid)
}

fn watch(pid: u32) {
    unhook();
    let hook = |event| unsafe { SetWinEventHook(event, event, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT) };
    // It comes without a height and only then grows. Until it has one it could
    // still be the notification centre, so that moment is waited for.
    HOOKS.set(Some((pid, [hook(EVENT_OBJECT_SHOW), hook(EVENT_OBJECT_LOCATIONCHANGE)])));
}

fn hide_if_banner(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        if !IsWindowVisible(h).as_bool() || GetWindowRect(h, &mut r).is_err() {
            return;
        }
        if is_banner(r.right - r.left, r.bottom - r.top, GetDpiForWindow(h), GetForegroundWindow() == h) {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && ON.get() && of_class(hwnd) {
        hide_if_banner(hwnd);
    }
}

unsafe extern "system" fn on_uncloaked(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && ON.get() && of_class(hwnd) && of_host(hwnd) {
        hide_if_banner(hwnd);
        TELL.with_borrow(|t| {
            if let Some(tx) = t {
                tx.send(AppEvent::BannerCame);
            }
        });
    }
}

fn of_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    // SAFETY: CLASS is a static string literal.
    buf[..n.min(buf.len())] == *unsafe { CLASS.as_wide() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_button_under_that_heading_is_pressed() {
        let parts: Vec<(bool, String)> = [(false, "Mail"), (true, "Yes"), (false, "Sound"), (false, "Plugged in?"), (true, "No"), (true, "Yes")].map(|(b, n)| (b, n.to_string())).into();
        assert_eq!(button_under(&parts, "Sound", "Yes"), Some(5));
        assert_eq!(button_under(&parts, "Mail", "Yes"), Some(1));
        assert_eq!(button_under(&parts, "Sound", "Maybe"), None);
        assert_eq!(button_under(&parts, "Gone", "Yes"), None);
        assert_eq!(button_under(&parts, "", "Yes"), None);
    }

    /// Asks a question of its own, silently, and answers it as the island would.
    #[test]
    #[ignore = "shows a notification for a moment"]
    fn live_an_answer_reaches_an_app_that_only_windows_can_call() {
        live_ask("<action content='Yes' arguments='said=yes'/><action content='No' arguments='said=no'/>", "No", None, "said=no ");
    }

    #[test]
    #[ignore = "shows a notification for a moment"]
    fn live_a_choice_from_a_list_reaches_it_too() {
        let all: String = ["Headphone", "Headset", "Line Out", "Speaker Out", "Mic In"].iter().enumerate().map(|(i, d)| format!("<selection id='d{i}' content='{d}'/>")).collect();
        live_ask(&format!("<input id='dev' type='selection' defaultInput='d0'>{all}</input><action content='OK' arguments='done'/>"), "OK", Some("Speaker Out"), "done d3");
    }

    fn live_ask(actions: &str, label: &str, pick: Option<&str>, want: &str) {
        use windows::Data::Xml::Dom::XmlDocument;
        use windows::Foundation::TypedEventHandler;
        use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
        use windows::core::{HSTRING, IInspectable, Interface};
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let xml = XmlDocument::new().unwrap();
        xml.LoadXml(&HSTRING::from(format!("<toast><visual><binding template='ToastGeneric'><text>Skerrin asks</text><text>Only a test</text></binding></visual><actions>{actions}</actions><audio silent='true'/></toast>"))).unwrap();
        let toast = ToastNotification::CreateToastNotification(&xml).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        toast
            .Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, e| {
                let args = e.as_ref().and_then(|e| e.cast::<ToastActivatedEventArgs>().ok()).map(|a| {
                    let picked = a.UserInput().and_then(|i| i.Lookup(&HSTRING::from("dev"))).and_then(|v| v.cast::<windows::Foundation::IPropertyValue>()).and_then(|v| v.GetString());
                    format!("{} {}", a.Arguments().unwrap_or_default().to_string_lossy(), picked.unwrap_or_default().to_string_lossy())
                });
                let _ = tx.send(args.unwrap_or_default());
                Ok(())
            }))
            .unwrap();
        let app = r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";
        let by = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app)).unwrap();
        by.Show(&toast).unwrap();
        let from = std::time::Instant::now();
        came();
        // NP_BY_HAND: the button on the island is clicked instead.
        while std::env::var_os("NP_BY_HAND").is_none() && !press("Skerrin asks", label, pick) && from.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("pressed after {} ms", from.elapsed().as_millis());
        let said = rx.recv_timeout(std::time::Duration::from_secs(5));
        let _ = by.Hide(&toast);
        assert_eq!(said.as_deref(), Ok(want));
    }
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

    #[test]
    fn a_banner_is_hidden_but_never_the_notification_centre() {
        assert!(is_banner(495, 190, 120, false));
        assert!(!is_banner(495, 1300, 120, false));
        assert!(!is_banner(495, 190, 120, true), "opened by the user");
        assert!(!is_banner(1920, 1080, 96, false) && !is_banner(495, 0, 120, false), "no height yet: not known");
    }

    /// Watches for ten seconds: send a notification meanwhile.
    #[test]
    #[ignore = "hides a banner on this PC"]
    fn live_the_first_banner_is_noticed_without_knowing_its_process() {
        let (tx, rx) = EventSender::new(Default::default());
        ON.set(true);
        TELL.set(Some(tx.clone()));
        // As at sign-in: nothing is known of the process, and no sweep.
        watch_for_first();
        let from = std::time::Instant::now();
        let mut told = 0;
        while from.elapsed().as_secs() < 10 {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            told += std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(e, AppEvent::BannerCame)).count();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        set(false, &tx);
        assert!(told > 0, "noticed");
    }
}
