#![windows_subsystem = "windows"]
// Modules are wired up task by task; remove this allow in Task 17.
#![allow(dead_code)]

#[macro_use]
mod i18n;
mod ai;
mod app;
mod autostart;
mod calendar;
mod clipboard;
mod controls;
mod notes;
mod notifications;
mod config;
mod events;
mod kept;
mod layout;
mod log;
mod monitors;
mod music;
mod net;
mod panels;
mod settings;
mod shelf;
mod setup;
mod store;
mod support;
mod taskbar;
mod popups;
mod presence;
mod preview;
mod render;
mod screentime;
mod search;
mod taskmgr;
mod todo;
mod tools;
mod ui;
mod update;
mod wallpaper;
mod widgets;
mod window;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, TerminateProcess};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, FindWindowW, GetMessageW, GetShellWindow, MSG, PostMessageW, TranslateMessage};
use windows::System::DispatcherQueueController;
use windows::core::{PCWSTR, Result, w};

pub const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\Islet.Personal.SingleInstance");

struct SingleInstanceMutex(HANDLE);

impl SingleInstanceMutex {
    fn release(mut self) {
        self.close();
    }

    fn close(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

impl Drop for SingleInstanceMutex {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MessageStep {
    Message,
    Quit,
    Error,
}

fn classify_get_message(ret: i32) -> MessageStep {
    if ret == -1 {
        MessageStep::Error
    } else if ret == 0 {
        MessageStep::Quit
    } else {
        MessageStep::Message
    }
}

fn finalize_exit(
    shutdown_taskbar: impl FnOnce(),
    release_mutex: impl FnOnce(),
    restart_requested: bool,
    spawn_new: impl FnOnce(),
) {
    shutdown_taskbar();
    release_mutex();
    if restart_requested {
        spawn_new();
    }
}

/// How often, and how far apart, the desktop and then its taskbar are looked
/// for at sign-in.
const DESKTOP_LOOKS: u32 = 600;
const DESKTOP_WAIT: std::time::Duration = std::time::Duration::from_millis(25);

fn main() {
    let res = run().inspect_err(|e| log::debug(&format!("fatal: {e}")));
    end(res.is_err() as i32)
}

/// The end, at once. Everything is saved and given back by now.
///
/// Leaving the usual way, Windows stops all other threads and only then lets go
/// of what this one still holds, a graphics device among it. Intel's driver
/// then waits for its own threads, for ever and with a whole processor core.
fn end(code: i32) -> ! {
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::exit(code)
}

/// What windows with glass need on their thread. Keep it while they are there.
pub fn ui_thread() -> Result<DispatcherQueueController> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Drag-out of clipboard items needs OLE on the UI thread.
        windows::Win32::System::Ole::OleInitialize(None)?;
        // The compositor needs a DispatcherQueue on this (UI) thread.
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })
    }
}

fn run() -> Result<()> {
    let started = std::time::Instant::now();
    // `islet.exe --settings` opens the Settings window.
    let args: Vec<String> = std::env::args().collect();
    // `islet.exe --watchdog <pid> [--created <filetime>]` restores Windows'
    // taskbar if that process dies while it is hidden. Not a second instance of the app.
    if let Some(target) = taskbar::watchdog::parse_args(&args) {
        taskbar::watchdog::run(target);
        return Ok(());
    }
    // Load config once and reuse across language init, setup check, and App::new.
    let (cfg, config_text, cfg_err) = app::load_startup_config();
    log::debug(&format!("startup: config loaded in {} ms", started.elapsed().as_millis()));
    // The words' language, for the setup window too.
    i18n::apply(&cfg.general.language);
    // Installing, updating, removing.
    let exe = std::env::current_exe().unwrap_or_default();
    if let Some(job) = setup::job(&exe, &args[1.min(args.len())..]) {
        end(setup::run(job));
    }
    let settings = args.iter().any(|a| a == "--settings");
    let signing_in = args.iter().any(|a| a == autostart::AT_SIGN_IN);
    unsafe {
        let mutex = SingleInstanceMutex(CreateMutexW(None, true, SINGLE_INSTANCE_MUTEX)?);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !signing_in
                && let Ok(existing) = FindWindowW(window::overlay::CLASS_NAME, None) {
                let _ = PostMessageW(Some(existing), events::WM_APP_SHOW, WPARAM(settings as usize), LPARAM(0));
            }
            return Ok(());
        }

        // So early there may be no desktop yet to draw on.
        let wait_for = |there: &dyn Fn() -> bool| {
            for _ in 0..DESKTOP_LOOKS {
                if !signing_in || there() {
                    break;
                }
                std::thread::sleep(DESKTOP_WAIT);
            }
        };
        wait_for(&|| !GetShellWindow().is_invalid());

        // A run that ended without restoring Windows' taskbar left a marker.
        // With the dock on, it takes over the taskbar as it is, still hidden.
        if !taskbar::takes_over(&cfg.taskbar) {
            taskbar::explorer::recover_at_startup();
        }
        store::come_back_after_updates();
        let _queue = ui_thread()?;

        // Ready before the wait below, so that costs no time of its own.
        let dev = render::device::RenderDevice::new()?;
        // A window made while Explorer is still building the desktop never gets
        // the glass: Windows paints it black for as long as it lives. The dock,
        // which waits for Explorer's taskbar, always had it.
        wait_for(&|| taskbar::explorer::explorer_main_tray().is_some());
        let hwnd = window::overlay::create()?;
        let (tx, rx) = events::EventSender::new(hwnd);
        if let Some(e) = cfg_err {
            log::debug(&e.to_string());
        }
        let app = app::App::new(cfg, config_text, dev, tx, rx, started)?;
        window::overlay::attach(hwnd, Box::new(app));
        log::debug(&format!("startup: entering message loop at {} ms", started.elapsed().as_millis()));
        if settings {
            let _ = PostMessageW(Some(hwnd), events::WM_APP_SHOW, WPARAM(1), LPARAM(0));
        }

        let mut msg = MSG::default();
        let mut loop_err = None;
        loop {
            match classify_get_message(GetMessageW(&mut msg, None, 0, 0).0) {
                MessageStep::Message => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                MessageStep::Quit => break,
                MessageStep::Error => {
                    let err = windows::core::Error::from_thread();
                    log::debug(&format!("message loop error: {err}"));
                    loop_err = Some(err);
                    break;
                }
            }
        }
        let restart = app::take_restart_requested();
        finalize_exit(
            taskbar::shutdown,
            || mutex.release(),
            restart && loop_err.is_none(),
            || {
                if let Ok(exe) = std::env::current_exe()
                    && let Err(e) = std::process::Command::new(exe).spawn()
                {
                    log::debug(&format!("restart failed: {e}"));
                }
            },
        );
        if let Some(err) = loop_err {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    use windows::core::HSTRING;

    #[test]
    fn get_message_classifies_error_quit_and_message() {
        assert_eq!(classify_get_message(-1), MessageStep::Error);
        assert_eq!(classify_get_message(0), MessageStep::Quit);
        assert_eq!(classify_get_message(1), MessageStep::Message);
        assert_eq!(classify_get_message(42), MessageStep::Message);
    }

    #[test]
    fn restart_intent_is_recorded_and_cleared_on_take() {
        let _ = app::take_restart_requested();
        assert!(!app::take_restart_requested());
        app::request_restart();
        assert!(app::take_restart_requested());
        assert!(!app::take_restart_requested());
    }

    #[test]
    fn finalize_exit_orders_shutdown_then_mutex_release_then_respawn() {
        let steps = std::cell::RefCell::new(Vec::new());
        finalize_exit(
            || steps.borrow_mut().push("shutdown"),
            || steps.borrow_mut().push("release_mutex"),
            true,
            || steps.borrow_mut().push("spawn"),
        );
        assert_eq!(*steps.borrow(), vec!["shutdown", "release_mutex", "spawn"]);
    }

    #[test]
    fn finalize_exit_on_normal_quit_does_not_spawn() {
        let steps = std::cell::RefCell::new(Vec::new());
        finalize_exit(
            || steps.borrow_mut().push("shutdown"),
            || steps.borrow_mut().push("release_mutex"),
            false,
            || steps.borrow_mut().push("spawn"),
        );
        assert_eq!(*steps.borrow(), vec!["shutdown", "release_mutex"]);
    }

    #[test]
    fn single_instance_mutex_is_held_during_shutdown_and_released_before_spawn() {
        let name = HSTRING::from(format!("Local\\Islet.RestartOrderTest.{}", std::process::id()));
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }.expect("create test mutex");
        let mutex = SingleInstanceMutex(handle);
        let mut saw_held_during_shutdown = false;
        let mut saw_released_before_spawn = false;

        finalize_exit(
            || unsafe {
                if let Ok(h) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) {
                    saw_held_during_shutdown = true;
                    let _ = CloseHandle(h);
                }
            },
            || mutex.release(),
            true,
            || unsafe {
                let err = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())).unwrap_err();
                saw_released_before_spawn = WIN32_ERROR::from_error(&err) == Some(ERROR_FILE_NOT_FOUND);
            },
        );

        assert!(saw_held_during_shutdown);
        assert!(saw_released_before_spawn);
    }
}
