//! What is being said, from Windows' Live captions, on the island.
//!
//! A video's own subtitles can't be read from outside the browser, but Windows
//! writes down whatever the PC plays, on the PC itself. Its bar lies across the
//! whole screen, though. So it runs unseen while the island shows its text.
//!
//! Only while the Music tab's switch is on: a thread looks at the text a few
//! times a second. If a later Windows builds that window differently, its bar
//! simply stays in sight. It is never hidden while it has a question to ask,
//! such as which language to fetch.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement, TreeScope_Descendants, UIA_AutomationIdPropertyId};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, IsWindow, PostMessageW, SM_CYVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SetWindowPos, ShowWindow, WM_CLOSE,
};
use windows::core::{BSTR, PCWSTR, Result, w};

use crate::events::{AppEvent, EventSender};
use crate::log;

const CLASS: PCWSTR = w!("LiveCaptionsDesktopWindow");
/// The text it writes, and what stands there before the first words.
const TEXT_ID: &str = "CaptionsTextBlock";
const READY_ID: &str = "ReadyToCaptionTextBlock";
const LOOK: Duration = Duration::from_millis(100);
const START_MOST: Duration = Duration::from_secs(12);
/// Words stay this long after the last new one.
const STAY: Duration = Duration::from_secs(5);
/// Letters on a line of the island, and how many lines.
const LINE: usize = 46;
const LINES: usize = 2;

/// Live captions, for as long as this lives.
pub struct Captions {
    stop: Arc<AtomicBool>,
}

impl Captions {
    pub fn start(tx: EventSender) -> Captions {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        crate::net::spawn("captions", move || {
            if let Err(e) = run(&tx, &s) {
                log::debug(&format!("captions: {e}"));
            }
            // Closed from outside, or it never came: the switch goes off.
            if !s.load(Ordering::Relaxed) {
                tx.send(AppEvent::Captions(Some(false)));
            }
        });
        Captions { stop }
    }

    #[cfg(test)]
    pub fn for_a_picture() -> Captions {
        Captions { stop: Arc::new(AtomicBool::new(false)) }
    }
}

impl Drop for Captions {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Ends Live captions together with this app, however that ends: unseen, it
/// would go on listening with no way to tell.
struct Leash(HANDLE);

impl Leash {
    fn on(hwnd: HWND) -> Result<Leash> {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let job = Leash(CreateJobObjectW(None, None)?);
            let mut l = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const l).cast(), size_of_val(&l) as u32)?;
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)?;
            let done = AssignProcessToJobObject(job.0, process);
            let _ = CloseHandle(process);
            done?;
            Ok(job)
        }
    }
}

impl Drop for Leash {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn window() -> Option<HWND> {
    unsafe { FindWindowW(CLASS, None) }.ok().filter(|h| !h.is_invalid())
}

fn place(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some((r.left, r.top))
}

fn put(hwnd: HWND, (x, y): (i32, i32)) {
    if let Err(e) = unsafe { SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) } {
        log::debug(&format!("captions window: {e}"));
    }
}

/// Below every screen. Hidden outright the window no longer says what it
/// writes, made see-through it puts its own opacity back with the first word,
/// and a region it ignores.
fn out_of_sight() -> i32 {
    unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) + 200 }
}

fn run(tx: &EventSender, stop: &AtomicBool) -> Result<()> {
    if window().is_none() {
        crate::controls::access::set_live_captions(true);
    }
    let begun = Instant::now();
    let hwnd = loop {
        if let Some(h) = window() {
            break h;
        }
        if begun.elapsed() > START_MOST {
            return Ok(());
        }
        std::thread::sleep(LOOK / 10);
    };
    // Only what is tied to us may go out of sight.
    let leash = Leash::on(hwnd).inspect_err(|e| {
        #[cfg(test)]
        println!("leash: {e}");
        log::debug(&format!("captions leash: {e}"))
    });
    let res = follow(tx, stop, hwnd, leash.is_ok());
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            // The leash would end it before it has put its things away.
            let asked = Instant::now();
            while IsWindow(Some(hwnd)).as_bool() && asked.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(LOOK);
            }
        }
    }
    tx.send(AppEvent::Said(String::new()));
    res
}

fn follow(tx: &EventSender, stop: &AtomicBool, hwnd: HWND, may_hide: bool) -> Result<()> {
    let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    let by_id = |id: &str| unsafe { uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(BSTR::from(id))) };
    let (text, ready) = (by_id(TEXT_ID)?, by_id(READY_ID)?);
    let root = unsafe { uia.ElementFromHandle(hwnd)? };
    let find = |c: &IUIAutomationCondition| unsafe { root.FindFirst(TreeScope_Descendants, c) }.ok();
    let mut line: Option<IUIAutomationElement> = None;
    // Where it was, for when it asks something, and for its next start.
    let mut home: Option<(i32, i32)> = None;
    let below = out_of_sight();
    let (mut said, mut shown, mut since) = (String::new(), String::new(), Instant::now());
    while !stop.load(Ordering::Relaxed) && unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        let now = line.as_ref().and_then(|l| unsafe { l.CurrentName() }.ok()).map(|s| String::from_utf16_lossy(&s));
        if now.is_none() {
            line = find(&text);
        }
        let works = now.is_some() || line.is_some() || find(&ready).is_some();
        // Looked at each time: it may have gone back by itself.
        let at = place(hwnd);
        let unseen = at.is_some_and(|a| a.1 >= below);
        if may_hide && works && !unseen {
            home = at.or(home);
            put(hwnd, (home.map_or(0, |h| h.0), below));
        } else if !works && unseen {
            put(hwnd, home.unwrap_or_default());
        }
        if let Some(now) = now
            && now != said
        {
            (said, since) = (now, Instant::now());
        }
        let want = if since.elapsed() < STAY { last_lines(&said, LINE, LINES) } else { String::new() };
        if want != shown {
            shown.clone_from(&want);
            tx.send(AppEvent::Said(want));
        }
        std::thread::sleep(if home.is_none() && may_hide { LOOK / 10 } else { LOOK });
    }
    if let Some(h) = home {
        // Unseen until it is gone; it remembers this place for its next start.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        put(hwnd, h);
    }
    Ok(())
}

/// The last `lines` lines of `text`, broken after about `width` letters. They
/// are broken from the front, so a line stays as it is while words are added.
fn last_lines(text: &str, width: usize, lines: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in text.lines() {
        let mut line = String::new();
        for word in part.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out[out.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_two_lines_show_and_stay_put_while_words_are_added() {
        let said = "The quick brown fox jumps over the lazy dog and then it sleeps";
        assert_eq!(last_lines(said, 20, 2), "dog and then it\nsleeps");
        assert_eq!(last_lines(&format!("{said} well"), 20, 2), "dog and then it\nsleeps well");
        assert_eq!(last_lines("One.\n\n Two. ", 20, 2), "One.\nTwo.");
        assert_eq!((last_lines("", 20, 2), last_lines("word", 2, 2)), (String::new(), "word".into()));
    }

    #[test]
    #[ignore = "starts Live captions and speaks one quiet sentence"]
    fn live_captions_are_read_unseen_and_end_with_us() {
        assert!(window().is_none(), "Live captions are in use");
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let (tx, rx) = EventSender::new(HWND::default());
        let on = Captions::start(tx);
        std::thread::sleep(Duration::from_secs(4));
        let h = window().expect("it started");
        assert!(place(h).unwrap().1 >= out_of_sight(), "out of sight");
        // For a look at the screen itself (scripts wait for this line).
        println!("listening");
        let say = "Add-Type -AssemblyName System.Speech; $v = New-Object System.Speech.Synthesis.SpeechSynthesizer; $v.Volume = 25; $v.Speak('The quick brown fox jumps over the lazy dog.')";
        std::process::Command::new("powershell").args(["-NoProfile", "-Command", say]).status().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let said: Vec<String> = rx.try_iter().filter_map(|e| if let AppEvent::Said(s) = e { Some(s) } else { None }).collect();
        assert!(said.iter().any(|s| s.to_lowercase().contains("lazy dog")), "{} texts came", said.len());
        assert!(place(h).unwrap().1 >= out_of_sight(), "still out of sight");
        drop(on);
        std::thread::sleep(Duration::from_secs(3));
        assert!(window().is_none(), "it ended");
    }
}
