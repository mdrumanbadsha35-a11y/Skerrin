//! A note about a crash, for the next start: what stopped where in the program,
//! and on which Windows. It stays on this PC until somebody sends it.
//!
//! It says nothing about what was going on: the words of an error can have a
//! message or a file's name in them, so only those written in the program are
//! taken. Written with nothing from the heap, which may be what broke.

use std::fmt::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HMODULE};
use windows::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, WriteFile};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, RtlCaptureStackBackTrace, SetUnhandledExceptionFilter};
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{HSTRING, PCWSTR};

use crate::config::data_dir;

/// So many calls that led there.
const FRAMES: usize = 32;
const CONTINUE_SEARCH: i32 = 0;

struct Place {
    file: HSTRING,
    /// The program's version and Windows' build.
    head: String,
}

static PLACE: OnceLock<Place> = OnceLock::new();
/// A panic ends in an exception of its own: only the first one is noted.
static NOTED: AtomicBool = AtomicBool::new(false);

/// Written by a crash, and kept until the next one.
fn new_file() -> PathBuf {
    data_dir().join("crash.new")
}

pub fn file() -> PathBuf {
    data_dir().join("crash.txt")
}

/// From now on a crash leaves a note.
pub fn watch() {
    watch_into(new_file());
}

fn watch_into(file: PathBuf) {
    let mut v = Default::default();
    let _ = unsafe { RtlGetVersion(&mut v) };
    let copy = if crate::store::STORE { ", from the Store" } else { "" };
    let head = format!("Skerrin {}{copy}, Windows {}.{}.{}", env!("CARGO_PKG_VERSION"), v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber);
    let _ = PLACE.set(Place { file: HSTRING::from(file.as_path()), head });
    std::panic::set_hook(Box::new(|info| {
        // Words put together while running may name somebody or something.
        let said = info.payload().downcast_ref::<&'static str>().copied();
        note(|n| {
            if let Some(at) = info.location() {
                let _ = writeln!(n, "At {}:{}", in_source(at.file()), at.line());
            }
            if let Some(said) = said {
                let _ = writeln!(n, "{said}");
            }
        });
    }));
    unsafe {
        SetUnhandledExceptionFilter(Some(on_exception));
    }
}

/// A file of the program's source, without the folder it was built in.
fn in_source(path: &str) -> &str {
    path.rfind("\\src\\").or_else(|| path.rfind("/src/")).map_or(path, |i| &path[i + 1..])
}

unsafe extern "system" fn on_exception(p: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows hands over what it knows of the exception, or nothing.
    let record = unsafe { p.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) };
    note(|n| {
        if let Some(r) = record {
            let _ = write!(n, "Exception {:08X} at ", r.ExceptionCode.0 as u32);
            place_of(n, r.ExceptionAddress as usize);
        }
    });
    CONTINUE_SEARCH
}

/// Text in a room of its own; what doesn't fit is left out.
struct Text {
    all: [u8; 6000],
    n: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.all.len() - self.n;
        let part = &s.as_bytes()[..s.len().min(room)];
        self.all[self.n..self.n + part.len()].copy_from_slice(part);
        self.n += part.len();
        Ok(())
    }
}

/// "skerrin.exe+1A2B": a file's name, never its folder.
fn place_of(n: &mut Text, address: usize) {
    let mut module = HMODULE::default();
    let mut name = [0u16; 512];
    let found = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(address as *const u16), &mut module) };
    if found.is_err() {
        let _ = writeln!(n, "?");
        return;
    }
    let len = unsafe { GetModuleFileNameW(Some(module), &mut name) } as usize;
    let path = &name[..len.min(name.len())];
    let from = path.iter().rposition(|c| *c == u16::from(b'\\')).map_or(0, |i| i + 1);
    for c in char::decode_utf16(path[from..].iter().copied()) {
        let _ = n.write_char(c.unwrap_or('?'));
    }
    let _ = writeln!(n, "+{:X}", address - module.0 as usize);
}

fn note(what: impl FnOnce(&mut Text)) {
    if NOTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(place) = PLACE.get() else { return };
    let mut n = Text { all: [0; 6000], n: 0 };
    let t = unsafe { GetLocalTime() };
    let _ = writeln!(n, "{}\n{:04}-{:02}-{:02} {:02}:{:02}", place.head, t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute);
    what(&mut n);
    let mut frames = [std::ptr::null_mut(); FRAMES];
    let many = unsafe { RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
    for f in &frames[..many.min(FRAMES)] {
        let _ = n.write_str("  ");
        place_of(&mut n, *f as usize);
    }
    unsafe {
        if let Ok(h) = CreateFileW(&place.file, GENERIC_WRITE.0, FILE_SHARE_NONE, None, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, None) {
            let _ = WriteFile(h, Some(&n.all[..n.n]), None, None);
            let _ = CloseHandle(h);
        }
    }
}

/// At the start: whether the last run left a note. True only once for each.
pub fn left_one() -> bool {
    std::fs::rename(new_file(), file()).is_ok()
}

/// The last note, if there ever was one.
pub fn last() -> Option<String> {
    std::fs::read_to_string(file()).ok().filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `crash_for_a_test` in a process of its own; what it noted.
    fn noted(how: &str) -> String {
        let file = std::env::temp_dir().join(format!("sk-crash-{how}-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["crash_for_a_test", "--ignored", "--test-threads=1"])
            .env("NP_CRASH", how)
            .env("NP_CRASH_FILE", &file)
            .output()
            .unwrap();
        assert!(!run.status.success());
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        text
    }

    /// Crashes on purpose; does nothing unless asked to by `noted`.
    #[test]
    #[ignore = "crashes; run by the tests here"]
    fn crash_for_a_test() {
        let Ok(how) = std::env::var("NP_CRASH") else { return };
        watch_into(std::env::var("NP_CRASH_FILE").unwrap().into());
        let secret = String::from("Anna wrote: see you at 6");
        match how.as_str() {
            "plain" => panic!("the list was empty"),
            "secret" => panic!("couldn't cut {secret:?}"),
            _ => unsafe { std::ptr::null_mut::<u32>().write_volatile(secret.len() as u32) },
        }
    }

    #[test]
    fn a_panic_says_where_and_what_the_program_itself_says() {
        let n = noted("plain");
        assert!(n.starts_with(concat!("Skerrin ", env!("CARGO_PKG_VERSION"))), "{n}");
        assert!(n.contains("Windows 10.0.") && n.contains("crash.rs:") && n.contains("the list was empty"), "{n}");
        assert!(n.matches(".exe+").count() > 3, "the calls that led there: {n}");
    }

    #[test]
    fn nothing_that_was_going_on_is_in_it() {
        let n = noted("secret");
        assert!(n.contains("crash.rs:"), "{n}");
        assert!(!n.contains("Anna") && !n.contains("couldn't cut"), "{n}");
        // Nor whose PC it is.
        let user = std::env::var("USERNAME").unwrap_or_default().to_lowercase();
        assert!(user.is_empty() || !n.to_lowercase().contains(&user), "{n}");
        assert!(!n.contains(":\\"), "no folders: {n}");
    }

    #[test]
    fn a_fault_below_the_program_is_noted_too() {
        let n = noted("fault");
        assert!(n.contains("Exception C0000005 at ") && n.contains(".exe+"), "{n}");
    }

    #[test]
    fn a_source_file_is_named_without_the_folder_it_was_built_in() {
        assert_eq!(in_source(r"C:\Users\somebody\.cargo\registry\src\index\windows-0.1\src\core.rs"), r"src\core.rs");
        assert_eq!(in_source(r"src\app.rs"), r"src\app.rs");
        assert_eq!(in_source("/rustc/abc/library/core/src/option.rs"), "src/option.rs");
    }
}
