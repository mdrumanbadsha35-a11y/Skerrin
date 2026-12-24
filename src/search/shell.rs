//! The apps Windows knows and icons for results, read on a thread of their
//! own; and showing a file in its folder.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHGetIDListFromObject, SHOpenFolderAndSelectItems, SIGDN, ShellExecuteW,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, Result, w};

use super::{AppItem, News};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::taskbar::icons::icon_pixels;
use crate::taskbar::pins::valid_app_id;

enum Ask {
    Apps,
    Icon { of: String, px: i32 },
}

/// Answers with `News::Apps` and `News::Icon`.
pub struct Shell(Sender<Ask>);

impl Shell {
    pub fn start(tx: EventSender) -> Shell {
        let (ask, asked) = channel();
        let spawned = std::thread::Builder::new().name("search-shell".into()).spawn(move || run(&asked, &tx));
        if let Err(e) = spawned {
            log::debug(&format!("app search thread failed: {e}"));
        }
        Shell(ask)
    }

    pub fn apps(&self) {
        let _ = self.0.send(Ask::Apps);
    }

    pub fn icon(&self, of: &str, px: i32) {
        let _ = self.0.send(Ask::Icon { of: of.into(), px });
    }
}

fn run(asked: &Receiver<Ask>, tx: &EventSender) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(ask) = asked.recv() {
        match ask {
            Ask::Apps => match apps() {
                Ok(list) => tx.send(AppEvent::Search(News::Apps(list))),
                Err(e) => log::debug(&format!("listing apps failed: {e}")),
            },
            // Without an icon the row keeps its plain glyph.
            Ask::Icon { of, px } => {
                if let Ok((w, h, pixels)) = icon_pixels(&of, px) {
                    tx.send(AppEvent::Search(News::Icon { of, size: (w, h), pixels }));
                }
            }
        }
    }
}

fn name_of(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

/// Every app in Windows' Applications folder (what Start lists).
fn apps() -> Result<Vec<AppItem>> {
    let mut out = Vec::new();
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut got = 0;
            items.Next(&mut next, Some(&mut got))?;
            let Some(item) = next[0].take().filter(|_| got == 1) else { break };
            let both = (name_of(&item, SIGDN_NORMALDISPLAY), name_of(&item, SIGDN_PARENTRELATIVEPARSING));
            if let (Some(name), Some(id)) = both {
                if valid_app_id(&id) && !crate::taskbar::startmenu::is_document(&id) {
                    out.push(AppItem { name, id });
                }
            }
        }
    }
    Ok(out)
}

/// The apps as last read, and how often that was.
static KNOWN: Mutex<(Vec<AppItem>, u64)> = Mutex::new((Vec::new(), 0));
static LOOKING: AtomicBool = AtomicBool::new(false);

/// The apps, unless `version` is the newest there is.
pub fn known_apps(version: u64) -> Option<(Vec<AppItem>, u64)> {
    let known = KNOWN.lock().ok()?;
    (known.1 != version).then(|| known.clone())
}

/// Reads the apps anew on a thread of its own; the old ones serve meanwhile.
pub fn look_for_apps() {
    if LOOKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("search-apps".into()).spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        match apps() {
            Ok(list) => {
                if let Ok(mut known) = KNOWN.lock()
                    && known.0 != list
                {
                    *known = (list, known.1 + 1);
                }
            }
            Err(e) => log::debug(&format!("listing apps failed: {e}")),
        }
        LOOKING.store(false, Ordering::Release);
    });
    if let Err(e) = spawned {
        log::debug(&format!("app list thread failed: {e}"));
        LOOKING.store(false, Ordering::Release);
    }
}

/// Starts app `id` as administrator; Windows asks first.
pub fn run_as_admin(id: &str) {
    if valid_app_id(id) {
        run_entry_as_admin(&format!("shell:AppsFolder\\{id}"));
    }
}

/// The same for a pin's entry. On a thread of its own: it takes until Windows'
/// question is answered.
pub fn run_entry_as_admin(entry: &str) {
    if entry.chars().any(char::is_control) {
        return;
    }
    let item = HSTRING::from(entry);
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let spawned = std::thread::Builder::new().name("run-as-admin".into()).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let done = ShellExecuteW(None, w!("runas"), &item, None, None, SW_SHOWNORMAL);
        if done.0 as isize <= 32 {
            log::debug("an app didn't start as administrator");
        }
    });
    if let Err(e) = spawned {
        log::debug(&format!("starting as administrator failed: {e}"));
    }
}

/// The apps Windows lists, as (name, AppUserModelID); none if they can't
/// be read. Call with COM started on this thread.
pub fn app_list() -> Vec<(String, String)> {
    match apps() {
        Ok(list) => list.into_iter().map(|a| (a.name, a.id)).collect(),
        Err(e) => {
            log::debug(&format!("listing apps failed: {e}"));
            Vec::new()
        }
    }
}

/// Opens the folder `path` is in, with it selected.
pub fn show_in_folder(path: &str) {
    let shown = || -> Result<()> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let list = SHGetIDListFromObject(&item)?;
            let done = SHOpenFolderAndSelectItems(list, None, 0);
            CoTaskMemFree(Some(list as *const _));
            done
        }
    };
    if let Err(e) = shown() {
        log::debug(&format!("showing a file in its folder failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live check (run with --ignored): Windows lists its apps. Counts only.
    #[test]
    #[ignore]
    fn apps_are_listed_on_this_pc() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let t = std::time::Instant::now();
        let list = apps().expect("apps");
        println!("{} apps in {} ms", list.len(), t.elapsed().as_millis());
        assert!(list.len() > 10);
    }
}
