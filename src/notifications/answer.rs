//! Buttons and answers of a notification, given back to the app it is from.
//!
//! Windows lets us read a notification's words, but not its buttons. Those are
//! in the file Windows keeps its notifications in, which is only read here: for
//! the one that was opened, and for a new one, to see if somebody calls. The way back is the documented one Windows
//! itself uses: the app names a COM class, `INotificationActivationCallback`.
//! Where any of this isn't there, a notification simply has no buttons.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::{PropVariantToGUID, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CLSIDFromString, CoAllowSetForegroundWindow, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Notifications::{INotificationActivationCallback, NOTIFICATION_USER_INPUT_DATA};
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{GUID, HSTRING, PCSTR, PCWSTR, s, w};

use super::toast::{self, By, Button, Toast};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::popups::banners;
use crate::render::image::decode_pixels;
use crate::taskbar::jumplist::{package_install_dir, resolve_ms_appdata};
use crate::taskbar::pins::{launch_app, valid_app_id};
use crate::taskbar::winwatch::PKEY_APP_USER_MODEL_ID;

const PKEY_TOAST_ACTIVATOR: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 26 };

const MOST_PICTURE_BYTES: u64 = 8 * 1024 * 1024;
const FACE_PX: u32 = 96;
const PICTURE_PX: u32 = 900;

/// A picture as premultiplied BGRA.
pub type Pixels = (u32, u32, Vec<u8>);

/// What was found out about the notification that was opened.
#[derive(Debug)]
pub struct Found {
    pub toast: Toast,
    pub face: Option<Pixels>,
    pub picture: Option<Pixels>,
}

#[derive(Debug)]
pub enum News {
    Found { id: u32, found: Option<Box<Found>> },
    /// Who it is from, whether it can be answered, and else what it asks: its
    /// buttons, and what any of them gives the app.
    Looks { id: u32, face: Option<Pixels>, answers: bool, buttons: Vec<Button>, inputs: Vec<(String, String)> },
    /// Only Windows could pass the button on, and it wasn't to be found: its
    /// notification centre was opened, to look oneself.
    Elsewhere { id: u32 },
    /// Somebody calls: notification `id` rings.
    Rings { id: u32, found: Box<Found> },
    /// The app took the answer or button of notification `id`, or didn't.
    Told { id: u32, ok: bool },
}

/// Finds out what notification `id` has besides its words.
pub fn look(id: u32, aumid: String, tx: EventSender) {
    crate::net::spawn("notification", move || {
        let found = read(id, &aumid).map(|t| Box::new(with_pictures(t, &aumid)));
        tx.send(AppEvent::Notif(News::Found { id, found }));
    });
}

fn tell_looks(id: u32, aumid: &str, toast: &Toast, tx: &EventSender) {
    let face = toast.face.as_deref().and_then(|s| picture(s, aumid, FACE_PX)).map(whole);
    let toast = reachable(toast.clone(), aumid);
    let answers = toast.field.is_some();
    let buttons = if answers { Vec::new() } else { toast.buttons.clone() };
    tx.send(AppEvent::Notif(News::Looks { id, face, answers, buttons, inputs: toast.inputs() }));
}

/// Finds the pictures of who wrote these (number, app), which have been there
/// for a while.
pub fn look_at_senders(all: Vec<(u32, String)>, tx: EventSender) {
    crate::net::spawn("notification", move || {
        for (id, aumid) in all {
            if let Some(toast) = read_now(id, &aumid) {
                tell_looks(id, &aumid, &toast, &tx);
            }
        }
    });
}

/// Says of each of these new notifications (number, app) whether it is a call,
/// or else how it looks.
pub fn listen_for_calls(new: Vec<(u32, String)>, tx: EventSender) {
    crate::net::spawn("notification", move || {
        for (id, aumid) in new {
            let toast = read(id, &aumid);
            if toast.as_ref().is_some_and(|t| !t.buttons.is_empty()) {
                banners::came();
            }
            match toast {
                Some(toast) if toast.call => tx.send(AppEvent::Notif(News::Rings { id, found: Box::new(with_pictures(toast, &aumid)) })),
                Some(toast) => tell_looks(id, &aumid, &toast, &tx),
                None => {}
            }
        }
    });
}

/// An app that names nothing to call takes no words from us. Its buttons work
/// where Windows shows them.
fn reachable(mut toast: Toast, aumid: &str) -> Toast {
    let by_app = toast.field.is_some() || toast.buttons.iter().any(|b| b.by == By::App);
    if by_app && receiver(aumid).is_none() {
        toast.field = None;
        toast.buttons.iter_mut().filter(|b| b.by == By::App).for_each(|b| b.by = By::Banner);
    }
    toast
}

fn with_pictures(toast: Toast, aumid: &str) -> Found {
    let toast = reachable(toast, aumid);
    let load = |src: &Option<String>, px| src.as_deref().and_then(|s| picture(s, aumid, px));
    let (face, picture) = (load(&toast.face, FACE_PX).map(whole), load(&toast.picture, PICTURE_PX));
    Found { toast, face, picture }
}

/// Presses `button` with these inputs, as on Windows' own banner.
pub fn press(id: u32, (aumid, _): (String, String), button: Button, mut inputs: Vec<(String, String)>, tx: EventSender) {
    let_come_forward();
    if let Some(c) = &button.choice {
        inputs.iter_mut().filter(|(list, _)| *list == c.list).for_each(|(_, chosen)| chosen.clone_from(&c.id));
    }
    crate::net::spawn("notification", move || {
        // The button on the banner, and what is to be picked from its list first.
        let (label, pick) = button.choice.as_ref().map_or((&button.label, None), |c| (&c.confirm, Some(button.label.as_str())));
        if button.by == By::Banner && !press_where_shown(id, &aumid, label, pick) {
            return tx.send(AppEvent::Notif(News::Elsewhere { id }));
        }
        let ok = button.by == By::Banner || tell(&aumid, button.by, &button.args, &inputs);
        tx.send(AppEvent::Notif(News::Told { id, ok }));
    });
}

/// On the banner while there is one, and else in Windows' notification centre.
fn press_where_shown(id: u32, aumid: &str, label: &str, pick: Option<&str>) -> bool {
    // All its words: an app may ask several things under the same heading.
    let words = store().and_then(|f| payload(&f, id, aumid)).map(|xml| toast::words(&xml)).unwrap_or_default();
    let asked = banners::Asked { words: &words, label, pick };
    banners::press(&asked) || banners::press_in_centre(&asked)
}

/// Opens the app at what notification `id` is about, or else just the app.
/// `then`: when it has been told.
pub fn open(id: u32, aumid: String, then: impl FnOnce() + Send + 'static) {
    let_come_forward();
    crate::net::spawn("notification", move || {
        let there = read(id, &aumid).is_some_and(|t| tell(&aumid, t.by, &t.launch, &t.inputs()));
        if !there {
            // Checked and opened as a shell item, never as a command line.
            launch_app(&aumid);
        }
        then();
    });
}

/// What opens the chat this notification is about; it says whether the app was
/// told.
pub fn opener(aumid: String, toast: &Toast) -> impl FnOnce() -> bool + Send + use<> {
    let_come_forward();
    let (by, launch, inputs) = (toast.by, toast.launch.clone(), toast.inputs());
    move || tell(&aumid, by, &launch, &inputs)
}

/// The app is another program: it may come to the front for this click.
fn let_come_forward() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

fn tell(aumid: &str, by: By, args: &str, inputs: &[(String, String)]) -> bool {
    match by {
        By::Link if toast::may_open(args) => {
            crate::controls::system::open(args);
            true
        }
        By::Link | By::Banner => false,
        By::App => receiver(aumid).is_some_and(|class| match call(class, aumid, args, inputs) {
            Ok(()) => true,
            Err(e) => {
                log::debug(&format!("notification: the app didn't answer: {e}"));
                false
            }
        }),
    }
}

fn call(class: GUID, aumid: &str, args: &str, inputs: &[(String, String)]) -> windows::core::Result<()> {
    let words: Vec<(HSTRING, HSTRING)> = inputs.iter().map(|(k, v)| (HSTRING::from(k), HSTRING::from(v))).collect();
    let data: Vec<NOTIFICATION_USER_INPUT_DATA> = words.iter().map(|(k, v)| NOTIFICATION_USER_INPUT_DATA { Key: PCWSTR(k.as_ptr()), Value: PCWSTR(v.as_ptr()) }).collect();
    unsafe {
        let app: INotificationActivationCallback = CoCreateInstance(&class, None, CLSCTX_LOCAL_SERVER)?;
        let _ = CoAllowSetForegroundWindow(&app, None);
        app.Activate(&HSTRING::from(aumid), &HSTRING::from(args), &data)
    }
}

/// The class that takes clicks for the app `aumid`: named in the registry, in
/// its package, or on its entry in the Start menu.
fn receiver(aumid: &str) -> Option<GUID> {
    if !valid_app_id(aumid) {
        return None;
    }
    if let Some(id) = class_value(&format!(r"AppUserModelId\{aumid}"), w!("CustomActivator")).and_then(|v| guid(&v)) {
        return served(id).then_some(id);
    }
    if let Some((family, app)) = aumid.split_once('!') {
        let manifest = std::fs::read_to_string(package_install_dir(family)?.join("AppxManifest.xml")).ok()?;
        return guid(&packaged(&manifest, app)?);
    }
    let menus = ["APPDATA", "ProgramData"].into_iter().filter_map(std::env::var_os);
    menus.map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs")).find_map(|d| on_shortcut(&d, aumid, 4)).filter(|c| served(*c))
}

/// Whether a program stands behind the class.
fn served(class: GUID) -> bool {
    class_value(&format!(r"CLSID\{{{class:?}}}\LocalServer32"), PCWSTR::null()).is_some()
}

fn class_value(key: &str, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, &HSTRING::from(key), name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let end = buf.iter().position(|c| *c == 0)?;
    (r == ERROR_SUCCESS && end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
}

fn guid(s: &str) -> Option<GUID> {
    let bare = s.trim().trim_matches(['{', '}']);
    unsafe { CLSIDFromString(&HSTRING::from(format!("{{{bare}}}"))).ok() }
}

/// The class the application `app` names in its package's manifest.
fn packaged(manifest: &str, app: &str) -> Option<String> {
    let doc = toast::document(manifest)?;
    let apps = doc.SelectNodes(&HSTRING::from("//*[local-name()='Application']")).ok()?;
    let own = apps.into_iter().find(|n| toast::attr(n, "Id") == app)?;
    let n = own.SelectSingleNode(&HSTRING::from(".//*[local-name()='ToastNotificationActivation']")).ok()?;
    Some(toast::attr(&n, "ToastActivatorCLSID")).filter(|c| !c.is_empty())
}

fn on_shortcut(dir: &Path, aumid: &str, deep: usize) -> Option<GUID> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        let found = if path.is_dir() {
            if deep > 0 { on_shortcut(&path, aumid, deep - 1) } else { None }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            shortcut(&path, aumid)
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

fn shortcut(path: &Path, aumid: &str) -> Option<GUID> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreFromParsingName(&HSTRING::from(path), None, GPS_DEFAULT).ok()?;
        let id = PropVariantToStringAlloc(&store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?).ok()?;
        let same = id.to_string().is_ok_and(|s| s.eq_ignore_ascii_case(aumid));
        CoTaskMemFree(Some(id.0 as *const _));
        if !same {
            return None;
        }
        PropVariantToGUID(&store.GetValue(&PKEY_TOAST_ACTIVATOR).ok()?).ok()
    }
}

/// Where a notification's picture lies on this PC. Ones on the web aren't
/// fetched, and none is taken from another computer.
fn on_disk(src: &str, aumid: &str, local: &str) -> Option<PathBuf> {
    let family = aumid.split('!').next().unwrap_or_default();
    if src.to_ascii_lowercase().starts_with("ms-appdata:") {
        return resolve_ms_appdata(src, local, family);
    }
    let path = match src.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("file:///") => crate::taskbar::jumplist::percent_decode(&src[8..]).replace('/', "\\"),
        _ => src.replace('/', "\\"),
    };
    let b = path.as_bytes();
    (b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\").then(|| PathBuf::from(path))
}

fn picture(src: &str, aumid: &str, px: u32) -> Option<Pixels> {
    let path = on_disk(src, aumid, &std::env::var("LOCALAPPDATA").ok()?)?;
    let about = std::fs::metadata(&path).ok()?;
    if !about.is_file() || about.len() > MOST_PICTURE_BYTES {
        return None;
    }
    decode_pixels(&std::fs::read(&path).ok()?, px).ok()
}

/// Pictures of who wrote are shown round. One with a shape of its own, as a
/// file's icon, gets as much room around it as it takes to stay whole.
fn whole(p: Pixels) -> Pixels {
    let (w, h, px) = &p;
    let (w, h) = (*w as usize, *h as usize);
    let seen = |x: usize, y: usize| px[(y * w + x) * 4 + 3] >= 16;
    if w == 0 || h == 0 || [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].into_iter().any(|(x, y)| seen(x, y)) {
        return p;
    }
    let all = || (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|(x, y)| seen(*x, *y));
    let Some((left, top, right, bottom)) = all().fold(None, |b: Option<(usize, usize, usize, usize)>, (x, y)| {
        Some(b.map_or((x, y, x, y), |(l, t, r, m)| (l.min(x), t.min(y), r.max(x), m.max(y))))
    }) else {
        return p;
    };
    let (cx, cy) = ((left + right + 1) as f32 / 2.0, (top + bottom + 1) as f32 / 2.0);
    let far = all().map(|(x, y)| (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy)).fold(0.0, f32::max);
    let side = (2.0 * far).ceil() as usize + 2;
    let (dx, dy) = ((side as f32 / 2.0 - cx).round() as isize, (side as f32 / 2.0 - cy).round() as isize);
    let mut out = vec![0u8; side * side * 4];
    for (x, y) in all() {
        let (tx, ty) = (x as isize + dx, y as isize + dy);
        if (0..side as isize).contains(&tx) && (0..side as isize).contains(&ty) {
            let (from, to) = ((y * w + x) * 4, (ty as usize * side + tx as usize) * 4);
            out[to..to + 4].copy_from_slice(&px[from..from + 4]);
        }
    }
    (side as u32, side as u32, out)
}

/// Windows tells of a new one a moment before it has written it down.
const LOOK_AGAIN_MS: [u64; 4] = [0, 60, 200, 600];

fn store() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\Windows\Notifications\wpndatabase.db"))
}

fn read_now(id: u32, aumid: &str) -> Option<Toast> {
    toast::read(&payload(&store()?, id, aumid)?)
}

fn read(id: u32, aumid: &str) -> Option<Toast> {
    let file = store()?;
    let xml = LOOK_AGAIN_MS.iter().find_map(|ms| {
        std::thread::sleep(std::time::Duration::from_millis(*ms));
        payload(&file, id, aumid)
    });
    if xml.is_none() {
        log::debug("notification: Windows' store doesn't have it");
    }
    toast::read(&xml?)
}

type Handle = *mut c_void;
type Open = unsafe extern "system" fn(*const c_char, *mut Handle, c_int, *const c_char) -> c_int;
type OfHandle = unsafe extern "system" fn(Handle) -> c_int;
type Prepare = unsafe extern "system" fn(Handle, *const c_char, c_int, *mut Handle, *mut *const c_char) -> c_int;
type OfNumber = unsafe extern "system" fn(Handle, c_int) -> c_int;
type BindNumber = unsafe extern "system" fn(Handle, c_int, i64) -> c_int;
type Column = unsafe extern "system" fn(Handle, c_int) -> *const c_void;

const READ_ONLY: c_int = 1;
const ROW: c_int = 100;
const BUSY_MS: c_int = 300;
const ASK: &CStr = c"select n.Payload, h.PrimaryId from Notification n join NotificationHandler h on h.RecordId = n.HandlerId where n.Id = ?1 and n.Type = 'toast'";

/// The XML of notification `id`, when it is of the app `aumid`. Read with the
/// SQLite that comes with Windows.
fn payload(file: &Path, id: u32, aumid: &str) -> Option<String> {
    let path = CString::new(file.to_str()?).ok()?;
    unsafe {
        let dll = LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let open: Open = std::mem::transmute(entry(dll, s!("sqlite3_open_v2"))?);
        let wait: OfNumber = std::mem::transmute(entry(dll, s!("sqlite3_busy_timeout"))?);
        let prepare: Prepare = std::mem::transmute(entry(dll, s!("sqlite3_prepare_v2"))?);
        let bind: BindNumber = std::mem::transmute(entry(dll, s!("sqlite3_bind_int64"))?);
        let step: OfHandle = std::mem::transmute(entry(dll, s!("sqlite3_step"))?);
        let blob: Column = std::mem::transmute(entry(dll, s!("sqlite3_column_blob"))?);
        let bytes: OfNumber = std::mem::transmute(entry(dll, s!("sqlite3_column_bytes"))?);
        let finish: OfHandle = std::mem::transmute(entry(dll, s!("sqlite3_finalize"))?);
        let close: OfHandle = std::mem::transmute(entry(dll, s!("sqlite3_close"))?);

        let mut db = null_mut();
        let mut row = null_mut();
        let mut out = None;
        let opened = open(path.as_ptr(), &mut db, READ_ONLY, std::ptr::null());
        if opened == 0 {
            wait(db, BUSY_MS);
            let prepared = prepare(db, ASK.as_ptr(), -1, &mut row, null_mut());
            let stepped = if prepared == 0 && bind(row, 1, i64::from(id)) == 0 { step(row) } else { 0 };
            if stepped != ROW {
                log::debug(&format!("notification store: prepared {prepared}, step {stepped}"));
            }
            if stepped == ROW {
                let column = |n| {
                    // The length is asked for after the bytes, as SQLite wants.
                    let at = blob(row, n).cast::<u8>();
                    let len = usize::try_from(bytes(row, n)).unwrap_or(0);
                    if at.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(at, len)).into_owned() }
                };
                let (xml, app) = (column(0), column(1));
                out = app.eq_ignore_ascii_case(aumid).then_some(xml);
            }
        }
        if opened != 0 {
            log::debug(&format!("notification store: open {opened}"));
        }
        finish(row);
        close(db);
        out
    }
}

fn entry(dll: HMODULE, name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe { GetProcAddress(dll, name) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_in_a_package_names_its_receiver_in_the_manifest() {
        let m = r#"<?xml version="1.0" encoding="utf-8"?><Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:desktop="http://schemas.microsoft.com/appx/manifest/desktop/windows10"><Applications><Application Id="Other"/><Application Id="App"><Extensions><desktop:Extension Category="windows.toastNotificationActivation"><desktop:ToastNotificationActivation ToastActivatorCLSID="bebd6a5e-1b14-4a57-a195-c772d28b6d15"/></desktop:Extension></Extensions></Application></Applications></Package>"#;
        let id = packaged(m, "App").unwrap();
        assert_eq!(guid(&id), Some(GUID::from_u128(0xbebd6a5e_1b14_4a57_a195_c772d28b6d15)));
        assert_eq!(packaged(m, "Other"), None);
        assert_eq!(guid("nonsense"), None);
    }

    #[test]
    fn a_files_icon_stays_whole_in_the_circle_and_a_photo_fills_it() {
        // A page, taller than wide, in a see-through square.
        let icon = |x: usize, y: usize| (12..36).contains(&x) && (4..44).contains(&y);
        let made = |solid: &dyn Fn(usize, usize) -> bool| (48u32, 48u32, (0..48 * 48).flat_map(|i| if solid(i % 48, i / 48) { [9, 9, 9, 255] } else { [0; 4] }).collect::<Vec<u8>>());
        let (w, h, px) = whole(made(&icon));
        assert_eq!(w, h);
        let r = w as f32 / 2.0;
        let kept: Vec<usize> = (0..(w * h) as usize).filter(|i| px[i * 4 + 3] == 255).collect();
        assert_eq!(kept.len(), 24 * 40, "all of it");
        assert!(kept.iter().all(|i| ((i % w as usize) as f32 + 0.5 - r).hypot((i / w as usize) as f32 + 0.5 - r) <= r), "within the circle");
        let photo = made(&|_, _| true);
        assert_eq!(whole(photo.clone()), photo);
        let nothing = made(&|_, _| false);
        assert_eq!(whole(nothing.clone()), nothing);
    }

    #[test]
    fn pictures_come_from_this_pc_only() {
        let at = |s: &str| on_disk(s, "Chat_1a2b!App", r"C:\L").map(|p| p.display().to_string());
        assert_eq!(at("file:///C:/My%20Pictures/a.png").as_deref(), Some(r"C:\My Pictures\a.png"));
        assert_eq!(at(r"D:\a.png").as_deref(), Some(r"D:\a.png"));
        assert_eq!(at("ms-appdata:///local/f/a.png").as_deref(), Some(r"C:\L\Packages\Chat_1a2b\LocalState\f\a.png"));
        for no in ["https://example.com/a.png", r"\\server\share\a.png", "file://server/a.png", "//server/a.png", "a.png", "ms-appdata:///local/../../a.png"] {
            assert_eq!(at(no), None, "{no}");
        }
    }

    #[test]
    #[ignore = "reads this PC's notifications: says how many have buttons, no words"]
    fn live_which_notifications_can_be_answered() {
        let _ui = crate::ui_thread();
        let file = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(r"Microsoft\Windows\Notifications\wpndatabase.db");
        for (id, app) in std::env::var("NP_NOTES").unwrap_or_default().split(';').filter_map(|p| p.split_once('=')) {
            let xml = payload(&file, id.parse().unwrap(), app);
            let t = xml.as_deref().and_then(toast::read);
            println!("{app}: read {}, buttons {:?}, field {}", xml.is_some(), t.as_ref().map(|t| t.buttons.len()), t.is_some_and(|t| t.field.is_some()));
        }
        for app in std::env::var("NP_APPS").unwrap_or_default().split(';').filter(|a| !a.is_empty()) {
            println!("{app}: receiver {:?}", receiver(app));
        }
    }

    type Heard = (String, String, Vec<(String, String)>);

    /// Takes a click like an app does, and says what came.
    #[windows::core::implement(INotificationActivationCallback)]
    struct App(std::sync::mpsc::Sender<Heard>);

    impl windows::Win32::UI::Notifications::INotificationActivationCallback_Impl for App_Impl {
        fn Activate(&self, app: &PCWSTR, args: &PCWSTR, data: *const NOTIFICATION_USER_INPUT_DATA, count: u32) -> windows::core::Result<()> {
            unsafe {
                let data = if count == 0 { &[] } else { std::slice::from_raw_parts(data, count as usize) };
                let said = data.iter().map(|d| (d.Key.to_string().unwrap(), d.Value.to_string().unwrap())).collect();
                self.0.send((app.to_string().unwrap(), args.to_string().unwrap(), said)).unwrap();
            }
            Ok(())
        }
    }

    #[windows::core::implement(windows::Win32::System::Com::IClassFactory)]
    struct Factory(std::sync::mpsc::Sender<Heard>);

    impl windows::Win32::System::Com::IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(&self, _outer: windows::core::Ref<windows::core::IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> windows::core::Result<()> {
            use windows::core::Interface;
            let app: INotificationActivationCallback = App(self.0.clone()).into();
            unsafe { app.query(iid, out).ok() }
        }
        fn LockServer(&self, _lock: windows::core::BOOL) -> windows::core::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_answer_reaches_the_app_word_for_word() {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, IClassFactory, REGCLS_MULTIPLEUSE};
        // A class of this test alone, known for as long as it runs.
        let class = GUID::new().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            let f: IClassFactory = Factory(tx).into();
            let known = CoRegisterClassObject(&class, &f, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE).unwrap();
            let words = "Größe? 👍 “ok”\nsecond line";
            call(class, "Chat!App", "reply=7", &[("words".into(), words.into()), ("when".into(), "15".into())]).unwrap();
            CoRevokeClassObject(known).unwrap();
            let (app, args, said) = rx.recv().unwrap();
            assert_eq!((app.as_str(), args.as_str()), ("Chat!App", "reply=7"));
            assert_eq!(said, [("words".to_string(), words.to_string()), ("when".into(), "15".into())]);
        })
        .join()
        .unwrap();
    }
}
