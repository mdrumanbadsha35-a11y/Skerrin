//! The watchdog: a tiny second copy of the exe (`--watchdog <pid> [--created <filetime>]`)
//! that waits for the main process to end and, if Windows' taskbar is still
//! hidden (the marker file exists) and no live Skerrin instance holds the
//! single-instance mutex, restores it. It holds no windows.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, INFINITE, OpenMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
use windows::core::PCWSTR;

use super::explorer;
use crate::log;

/// Parsed CLI arguments for `--watchdog <pid> [--created <filetime>]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WatchdogArgs {
    pub pid: u32,
    pub created: Option<u64>,
}

/// The pid after `--watchdog`, when this run is a watchdog.
#[cfg(test)]
pub fn watchdog_pid(args: &[String]) -> Option<u32> {
    parse_args(args).map(|a| a.pid)
}

/// Parses `--watchdog <pid> [--created <filetime>]`, when this run is a watchdog.
pub fn parse_args(args: &[String]) -> Option<WatchdogArgs> {
    let i = args.iter().position(|a| a == "--watchdog")?;
    let pid = args.get(i + 1)?.parse().ok()?;
    let created = match args.iter().position(|a| a == "--created") {
        Some(c) => Some(args.get(c + 1)?.parse().ok()?),
        None => None,
    };
    Some(WatchdogArgs { pid, created })
}

/// A running watchdog; dropping it ends it (the taskbar was turned off
/// cleanly, so there is nothing to watch).
pub struct Watchdog {
    child: std::process::Child,
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

fn process_creation_time(handle: HANDLE) -> Option<u64> {
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user).ok()? };
    Some(filetime_to_u64(created))
}

/// Starts a watchdog for this process.
pub fn spawn() -> Result<Watchdog, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--watchdog").arg(std::process::id().to_string());
    if let Some(created) = process_creation_time(unsafe { GetCurrentProcess() }) {
        cmd.arg("--created").arg(created.to_string());
    } else {
        log::debug("watchdog: couldn't read parent process creation time");
    }
    let child = cmd.spawn().map_err(|e| format!("watchdog failed to start: {e}"))?;
    Ok(Watchdog { child })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpenOutcome {
    InvalidParameter,
    AccessDenied,
    OtherError,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum IdentityCheck {
    Match,
    Mismatch,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WatchOutcome {
    ParentExited,
    ParentAlreadyGone,
    PidReused,
    AccessDenied,
    Uncertain,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MutexProbe {
    NotFound,
    LiveInstance,
    AccessDenied,
    OtherError,
}

fn classify_open_error(err: Option<WIN32_ERROR>) -> OpenOutcome {
    match err {
        Some(ERROR_INVALID_PARAMETER) => OpenOutcome::InvalidParameter,
        Some(ERROR_ACCESS_DENIED) => OpenOutcome::AccessDenied,
        _ => OpenOutcome::OtherError,
    }
}

fn outcome_from_open_error(open: OpenOutcome) -> WatchOutcome {
    match open {
        OpenOutcome::InvalidParameter => WatchOutcome::ParentAlreadyGone,
        OpenOutcome::AccessDenied => WatchOutcome::AccessDenied,
        OpenOutcome::OtherError => WatchOutcome::Uncertain,
    }
}

fn evaluate_identity(expected_created: Option<u64>, actual_created: Option<u64>) -> IdentityCheck {
    match (expected_created, actual_created) {
        (None, _) => IdentityCheck::Match,
        (Some(expected), Some(actual)) if expected == actual => IdentityCheck::Match,
        (Some(_), Some(_)) => IdentityCheck::Mismatch,
        (Some(_), None) => IdentityCheck::Unknown,
    }
}

fn evaluate_wait(wait_result: WAIT_EVENT) -> WatchOutcome {
    if wait_result == WAIT_OBJECT_0 {
        WatchOutcome::ParentExited
    } else {
        WatchOutcome::Uncertain
    }
}

fn classify_mutex_error(err: Option<WIN32_ERROR>) -> MutexProbe {
    match err {
        Some(ERROR_FILE_NOT_FOUND) => MutexProbe::NotFound,
        Some(ERROR_ACCESS_DENIED) => MutexProbe::AccessDenied,
        _ => MutexProbe::OtherError,
    }
}

fn parent_confirmed_gone(outcome: WatchOutcome) -> bool {
    matches!(outcome, WatchOutcome::ParentExited | WatchOutcome::ParentAlreadyGone | WatchOutcome::PidReused)
}

fn watch_parent(target: WatchdogArgs) -> WatchOutcome {
    let access = if target.created.is_some() {
        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
    } else {
        PROCESS_SYNCHRONIZE
    };
    let handle = match unsafe { OpenProcess(access, false, target.pid) } {
        Ok(h) => h,
        Err(e) => {
            let outcome = outcome_from_open_error(classify_open_error(WIN32_ERROR::from_error(&e)));
            log::debug(&format!("watchdog: can't watch {} ({outcome:?}): {e}", target.pid));
            return outcome;
        }
    };

    let identity = if target.created.is_some() {
        evaluate_identity(target.created, process_creation_time(handle))
    } else {
        IdentityCheck::Match
    };

    let outcome = match identity {
        IdentityCheck::Match => {
            let wait = unsafe { WaitForSingleObject(handle, INFINITE) };
            let out = evaluate_wait(wait);
            if out != WatchOutcome::ParentExited {
                log::debug(&format!("watchdog: wait on {} did not succeed (0x{:x})", target.pid, wait.0));
            }
            out
        }
        IdentityCheck::Mismatch => {
            log::debug(&format!("watchdog: pid {} creation time mismatch (PID reused)", target.pid));
            WatchOutcome::PidReused
        }
        IdentityCheck::Unknown => {
            log::debug(&format!("watchdog: can't verify creation time of {}", target.pid));
            WatchOutcome::Uncertain
        }
    };

    unsafe {
        let _ = CloseHandle(handle);
    }
    outcome
}

fn probe_mutex_by_name(name: PCWSTR) -> MutexProbe {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) {
            Ok(h) => {
                let _ = CloseHandle(h);
                MutexProbe::LiveInstance
            }
            Err(e) => {
                let probe = classify_mutex_error(WIN32_ERROR::from_error(&e));
                if probe != MutexProbe::NotFound {
                    log::debug(&format!("watchdog: single-instance mutex probe failed ({probe:?}): {e}"));
                }
                probe
            }
        }
    }
}

/// Watchdog mode: wait for `target` to end, verify no live Skerrin instance
/// holds the single-instance mutex, then restore Windows' taskbar if it was left hidden.
pub fn run(target: WatchdogArgs) {
    let outcome = watch_parent(target);
    if !parent_confirmed_gone(outcome) {
        log::debug(&format!("watchdog: skipping restore because parent exit is unconfirmed ({outcome:?})"));
        return;
    }
    let mutex = probe_mutex_by_name(crate::SINGLE_INSTANCE_MUTEX);
    if mutex != MutexProbe::NotFound {
        log::debug(&format!("watchdog: skipping restore because a live instance may be running ({mutex:?})"));
        return;
    }
    let marker = explorer::read_marker();
    let shutting_down = unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0;
    if let Some(m) = marker.filter(|_| should_restore_after_watch(outcome, mutex, true, shutting_down)) {
        log::debug("watchdog: Skerrin stopped with Windows' taskbar hidden; restoring it");
        explorer::restore(&m, &[]);
    }
}

/// Whether to give Windows' taskbar back once Skerrin has stopped. Not
/// while Windows shuts down or signs out: the next start takes over a taskbar
/// still hidden, instead of showing it and hiding it again (a blink, #21).
fn should_restore(hidden: bool, shutting_down: bool) -> bool {
    hidden && !shutting_down
}

fn should_restore_after_watch(outcome: WatchOutcome, mutex: MutexProbe, hidden: bool, shutting_down: bool) -> bool {
    parent_confirmed_gone(outcome) && mutex == MutexProbe::NotFound && should_restore(hidden, shutting_down)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_GEN_FAILURE, WAIT_ABANDONED, WAIT_FAILED, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    #[test]
    fn at_shutdown_the_taskbar_stays_hidden_for_the_next_start() {
        assert!(should_restore(true, false));
        assert!(!should_restore(true, true));
        assert!(!should_restore(false, false));
        assert!(!should_restore_after_watch(WatchOutcome::ParentExited, MutexProbe::NotFound, true, true));
        assert!(should_restore_after_watch(WatchOutcome::ParentExited, MutexProbe::NotFound, true, false));
    }

    #[test]
    fn watchdog_flag_needs_a_pid() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(watchdog_pid(&a(&["x.exe", "--watchdog", "42"])), Some(42));
        assert_eq!(watchdog_pid(&a(&["x.exe", "--watchdog"])), None);
        assert_eq!(watchdog_pid(&a(&["x.exe", "--settings"])), None);
    }

    #[test]
    fn parse_args_supports_optional_creation_time() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_args(&a(&["x.exe", "--watchdog", "42"])),
            Some(WatchdogArgs { pid: 42, created: None })
        );
        assert_eq!(
            parse_args(&a(&["x.exe", "--watchdog", "42", "--created", "133500000000000000"])),
            Some(WatchdogArgs { pid: 42, created: Some(133_500_000_000_000_000) })
        );
        assert_eq!(parse_args(&a(&["x.exe", "--watchdog", "42", "--created"])), None);
        assert_eq!(parse_args(&a(&["x.exe", "--watchdog", "42", "--created", "bad"])), None);
    }

    #[test]
    fn wait_result_only_accepts_wait_object_0() {
        assert_eq!(evaluate_wait(WAIT_OBJECT_0), WatchOutcome::ParentExited);
        assert_eq!(evaluate_wait(WAIT_FAILED), WatchOutcome::Uncertain);
        assert_eq!(evaluate_wait(WAIT_TIMEOUT), WatchOutcome::Uncertain);
        assert_eq!(evaluate_wait(WAIT_ABANDONED), WatchOutcome::Uncertain);
        assert_eq!(evaluate_wait(WAIT_EVENT(99)), WatchOutcome::Uncertain);

        assert!(should_restore_after_watch(evaluate_wait(WAIT_OBJECT_0), MutexProbe::NotFound, true, false));
        assert!(!should_restore_after_watch(evaluate_wait(WAIT_FAILED), MutexProbe::NotFound, true, false));
        assert!(!should_restore_after_watch(evaluate_wait(WAIT_TIMEOUT), MutexProbe::NotFound, true, false));
    }

    #[test]
    fn pid_creation_time_mismatch_is_detected() {
        assert_eq!(evaluate_identity(Some(100), Some(100)), IdentityCheck::Match);
        assert_eq!(evaluate_identity(Some(100), Some(200)), IdentityCheck::Mismatch);
        assert_eq!(evaluate_identity(Some(100), None), IdentityCheck::Unknown);
        assert_eq!(evaluate_identity(None, None), IdentityCheck::Match);

        // PID reuse means the original parent exited; restoration still requires no live instance.
        assert!(should_restore_after_watch(WatchOutcome::PidReused, MutexProbe::NotFound, true, false));
        assert!(!should_restore_after_watch(WatchOutcome::PidReused, MutexProbe::LiveInstance, true, false));
        assert!(!should_restore_after_watch(WatchOutcome::Uncertain, MutexProbe::NotFound, true, false));
    }

    #[test]
    fn open_process_errors_handle_access_denied_and_invalid_parameter_safely() {
        let invalid = outcome_from_open_error(classify_open_error(Some(ERROR_INVALID_PARAMETER)));
        assert_eq!(invalid, WatchOutcome::ParentAlreadyGone);
        assert!(should_restore_after_watch(invalid, MutexProbe::NotFound, true, false));
        assert!(!should_restore_after_watch(invalid, MutexProbe::LiveInstance, true, false));

        let denied = outcome_from_open_error(classify_open_error(Some(ERROR_ACCESS_DENIED)));
        assert_eq!(denied, WatchOutcome::AccessDenied);
        assert!(!should_restore_after_watch(denied, MutexProbe::NotFound, true, false));

        let other = outcome_from_open_error(classify_open_error(Some(ERROR_GEN_FAILURE)));
        assert_eq!(other, WatchOutcome::Uncertain);
        assert!(!should_restore_after_watch(other, MutexProbe::NotFound, true, false));

        let unknown = outcome_from_open_error(classify_open_error(None));
        assert_eq!(unknown, WatchOutcome::Uncertain);
        assert!(!should_restore_after_watch(unknown, MutexProbe::NotFound, true, false));
    }

    #[test]
    fn live_instance_mutex_blocks_restoration_and_fails_safely_on_access_denied() {
        assert_eq!(classify_mutex_error(Some(ERROR_FILE_NOT_FOUND)), MutexProbe::NotFound);
        assert_eq!(classify_mutex_error(Some(ERROR_ACCESS_DENIED)), MutexProbe::AccessDenied);
        assert_eq!(classify_mutex_error(Some(ERROR_GEN_FAILURE)), MutexProbe::OtherError);
        assert_eq!(classify_mutex_error(None), MutexProbe::OtherError);

        for outcome in [WatchOutcome::ParentExited, WatchOutcome::ParentAlreadyGone, WatchOutcome::PidReused] {
            assert!(should_restore_after_watch(outcome, MutexProbe::NotFound, true, false));
            assert!(!should_restore_after_watch(outcome, MutexProbe::LiveInstance, true, false));
            assert!(!should_restore_after_watch(outcome, MutexProbe::AccessDenied, true, false));
            assert!(!should_restore_after_watch(outcome, MutexProbe::OtherError, true, false));
        }
    }

    #[test]
    fn read_only_mutex_probe_detects_live_mutex_without_creating_it() {
        let name = HSTRING::from(format!("Local\\Skerrin.WatchdogProbeTest.{}", std::process::id()));
        // Absent mutex returns NotFound and must not be created by probing.
        assert_eq!(probe_mutex_by_name(PCWSTR(name.as_ptr())), MutexProbe::NotFound);
        assert_eq!(probe_mutex_by_name(PCWSTR(name.as_ptr())), MutexProbe::NotFound);

        // Existing mutex is detected as LiveInstance, and once closed returns NotFound again.
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }.expect("create test mutex");
        assert_eq!(probe_mutex_by_name(PCWSTR(name.as_ptr())), MutexProbe::LiveInstance);
        unsafe {
            let _ = CloseHandle(handle);
        }
        assert_eq!(probe_mutex_by_name(PCWSTR(name.as_ptr())), MutexProbe::NotFound);
    }

    #[test]
    fn current_process_creation_time_is_readable() {
        let ts = process_creation_time(unsafe { GetCurrentProcess() });
        assert!(ts.is_some_and(|v| v > 0));
    }
}
