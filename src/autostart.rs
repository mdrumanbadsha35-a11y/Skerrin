//! Start with Windows: a task of the user's own that runs as they sign in.
//!
//! A "Run" entry did this before. Windows works through those one after the
//! other and waits for each: behind a slow program the island came half a
//! minute late. A task for one's own account needs no administrator. Where it
//! can't be made (a company's rules), the Run entry still does it.

use std::path::Path;

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetKeyValueW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE: PCWSTR = w!("Skerrin");

/// How the task starts the app: it may be there before the desktop is.
pub const AT_SIGN_IN: &str = "--at-sign-in";
const APPROVED_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");

/// Windows notes there what was switched off on Task Manager's Startup page:
/// an odd first byte. That stays off, so no task goes round it.
fn switched_off(approved: Option<u8>) -> bool {
    approved.is_some_and(|b| b & 1 == 1)
}

fn approved() -> Option<u8> {
    let mut buf = [0u8; 64];
    let mut len = buf.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPROVED_KEY, VALUE, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    (r.is_ok() && len > 0).then_some(buf[0])
}

/// The Run value for `exe`: the quoted path (spaces are fine).
pub fn run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Whether the Run entry must change to match `want` (None = no entry).
pub fn needs_update(current: &Option<String>, want: &Option<String>) -> bool {
    current != want
}

/// Has Windows start this exe at sign-in, or no longer. Writes only when
/// something differs, so moving the exe re-points it. Not for the UI thread.
pub fn apply(enabled: bool) -> windows::core::Result<()> {
    if crate::store::STORE {
        crate::store::start_with_windows(enabled);
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), e.to_string()))?;
    let task = if enabled && !switched_off(approved()) {
        task::keep(&exe).inspect_err(|e| crate::log::debug(&format!("sign-in task: {e}"))).is_ok()
    } else {
        task::remove();
        false
    };
    let want = (enabled && !task).then(|| run_command(&exe));
    let current = read();
    if !needs_update(&current, &want) {
        return Ok(());
    }
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE | KEY_QUERY_VALUE, &mut key).ok()?;
        let res = match &want {
            Some(cmd) => {
                let wide: Vec<u8> = cmd.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect();
                RegSetValueExW(key, VALUE, None, REG_SZ, Some(&wide)).ok()
            }
            None => RegDeleteValueW(key, VALUE).ok(),
        };
        let _ = RegCloseKey(key);
        res
    }
}

/// What Islet had, as this was called: its entries go. Switched off in Task
/// Manager it stays off under the new name.
pub fn leave_former() {
    let old = w!("Islet");
    let mut buf = [0u8; 64];
    let mut len = buf.len() as u32;
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, APPROVED_KEY, old, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)).is_ok() && len > 0 {
            if switched_off(Some(buf[0])) {
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, APPROVED_KEY, VALUE, REG_BINARY.0, Some(buf.as_ptr().cast()), len);
            }
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED_KEY, old);
        }
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, old);
    }
    task::remove_former();
}

/// When the app is removed from this PC.
pub fn remove() -> windows::core::Result<()> {
    task::remove();
    if read().is_none() {
        return Ok(());
    }
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) }.ok()
}

fn read() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if r.is_err() {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// The task in Windows' Task Scheduler.
mod task {
    use std::path::Path;

    use windows::Win32::Foundation::VARIANT_BOOL;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::TaskScheduler::{ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{BSTR, Result};

    /// Everybody's tasks lie in one folder, so each account has its own name.
    pub(super) fn name(user: &str) -> String {
        named("Skerrin", user)
    }

    fn named(app: &str, user: &str) -> String {
        format!("{app} ({})", user.rsplit('\\').next().unwrap_or(user))
    }

    fn user() -> String {
        let var = |n| std::env::var(n).unwrap_or_default();
        format!("{}\\{}", var("USERDOMAIN"), var("USERNAME"))
    }

    fn escaped(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    /// What it does. As a plain task it would wait for mains power, be ended
    /// after three days, and run behind everything else (priority 7).
    pub(super) fn text(exe: &Path, user: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Skerrin as you sign in. Its switch is in Skerrin's settings.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>{args}</Arguments></Exec></Actions>
</Task>"#,
            user = escaped(user),
            exe = escaped(&exe.display().to_string()),
            args = super::AT_SIGN_IN,
        )
    }

    /// Whether the task Windows has starts `exe` as we want it.
    pub(super) fn is_ours(xml: &str, exe: &Path) -> bool {
        let has = |tag: &str, v: &str| xml.contains(&format!("<{tag}>{v}</{tag}>"));
        has("Command", &escaped(&exe.display().to_string())) && has("Arguments", super::AT_SIGN_IN) && has("Priority", "4")
    }

    fn folder() -> Result<ITaskFolder> {
        unsafe {
            // Says no when the thread has COM already; that is fine too.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let s: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let none = VARIANT::default();
            s.Connect(&none, &none, &none, &none)?;
            s.GetFolder(&BSTR::from("\\"))
        }
    }

    pub fn keep(exe: &Path) -> Result<()> {
        let user = user();
        let (f, name) = (folder()?, BSTR::from(name(&user)));
        unsafe {
            // One the user disabled in Task Scheduler is left as it is.
            if f.GetTask(&name).and_then(|t| t.Xml()).is_ok_and(|x| is_ours(&String::from_utf16_lossy(&x), exe)) {
                return Ok(());
            }
            let none = VARIANT::default();
            let t = f.RegisterTask(&name, &BSTR::from(text(exe, &user)), TASK_CREATE_OR_UPDATE.0, &none, &none, TASK_LOGON_INTERACTIVE_TOKEN, &none)?;
            t.SetEnabled(VARIANT_BOOL(-1))
        }
    }

    pub fn remove() {
        delete(&name(&user()));
    }

    pub fn remove_former() {
        delete(&named("Islet", &user()));
    }

    fn delete(name: &str) {
        let Ok(f) = folder() else { return };
        // Not there: nothing to do.
        let _ = unsafe { f.DeleteTask(&BSTR::from(name), 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_task_starts_at_once_on_battery_too_and_is_never_ended() {
        let exe = Path::new(r"E:\Me & You\skerrin.exe");
        let xml = task::text(exe, r"PC\me");
        for part in ["<UserId>PC\\me</UserId>", "Me &amp; You", "<ExecutionTimeLimit>PT0S<", "<DisallowStartIfOnBatteries>false<", "LeastPrivilege"] {
            assert!(xml.contains(part), "{part}");
        }
        assert!(task::is_ours(&xml, exe));
        assert!(!task::is_ours(&xml, Path::new(r"C:\moved\skerrin.exe")));
        assert_ne!(task::name(r"PC\me"), task::name(r"PC\you"));
    }

    #[test]
    fn what_task_manager_switched_off_stays_off() {
        assert!(switched_off(Some(3)) && !switched_off(Some(2)) && !switched_off(None));
    }

    #[test]
    fn run_command_quotes_the_exe_path() {
        assert_eq!(run_command(Path::new(r"E:\My Apps\skerrin.exe")), r#""E:\My Apps\skerrin.exe""#);
    }

    #[test]
    fn needs_update_only_when_entry_differs() {
        let want = Some("\"a\"".to_string());
        assert!(!needs_update(&want, &want));
        assert!(needs_update(&None, &want));
        assert!(needs_update(&Some("\"old\"".into()), &want));
        assert!(needs_update(&want, &None));
        assert!(!needs_update(&None, &None));
    }
}
