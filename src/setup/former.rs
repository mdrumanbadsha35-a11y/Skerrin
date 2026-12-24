//! Skerrin was called Islet until 1.4.3. Who has Islet gets Skerrin as an
//! update of it, or installs it beside it: either way it takes Islet's place,
//! with its settings and history, and nothing of the old name is left behind.

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW};
use windows::Win32::UI::Shell::FOLDERID_Programs;
use windows::core::{PCWSTR, w};

use super::install::{self, patiently};
use crate::log;

const NAME: &str = "Islet";
pub const EXE: &str = "islet.exe";
/// Its island's window, to end it by.
pub const CLASS_NAME: PCWSTR = w!("IsletOverlay");
/// The one its releases had: its updater asks for that.
pub const SETUP: &str = "Islet-Setup.exe";
const APPS_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Islet");
const DATA: &str = "data";

/// Whether `dir` has Islet in it, and not Skerrin already.
pub fn is_at(dir: &Path) -> bool {
    dir.join(EXE).is_file() && !dir.join(install::EXE).is_file()
}

/// Where Islet was installed, as Windows' list of apps has it.
pub fn installed() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPS_KEY, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let n = buf.iter().position(|c| *c == 0)?;
    let dir = (r.is_ok() && n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))?;
    (dir.is_absolute() && is_at(&dir)).then_some(dir)
}

/// The folder for what was in `dir`: beside it with the new name, or the same
/// where the user had chosen another name.
pub fn home_for(dir: &Path) -> PathBuf {
    let named = dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(NAME));
    if named { dir.with_file_name(install::NAME) } else { dir.into() }
}

/// Gives the whole folder its new name, once nothing runs in it. Where that
/// can't be (something else holds it, or there is one of that name), all stays
/// where it is, which works as well.
pub fn move_home(dir: &Path) -> PathBuf {
    let home = home_for(dir);
    if home == dir || home.exists() {
        return dir.into();
    }
    match patiently(|| std::fs::rename(dir, &home)) {
        Ok(()) => home,
        Err(e) => {
            log::debug(&format!("setup: the folder keeps its name: {e}"));
            dir.into()
        }
    }
}

/// Settings and history from `old` to `new`, which keeps any it has.
pub fn bring_data(old: &Path, new: &Path) -> io::Result<()> {
    let (from, to) = (old.join(DATA), new.join(DATA));
    if old == new || !from.is_dir() || to.exists() {
        return Ok(());
    }
    if std::fs::rename(&from, &to).is_ok() {
        return Ok(());
    }
    // Another drive: first all of it there, and only then gone here.
    let part = new.join("data.part");
    let _ = std::fs::remove_dir_all(&part);
    copy_all(&from, &part)?;
    std::fs::rename(&part, &to)?;
    let _ = std::fs::remove_dir_all(&from);
    Ok(())
}

fn copy_all(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let there = to.join(e.file_name());
        if e.file_type()?.is_dir() { copy_all(&e.path(), &there)? } else { _ = std::fs::copy(e.path(), there)? }
    }
    Ok(())
}

/// Takes Islet's program out of `dir`; the folder too, if nothing is left.
pub fn clear(dir: &Path) {
    for f in [EXE, "islet.old", "islet.new"] {
        let f = dir.join(f);
        // Its watchdog takes a moment to end.
        if f.exists()
            && let Err(e) = patiently(|| std::fs::remove_file(&f))
        {
            log::debug(&format!("setup: a file of Islet's is left: {e}"));
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Takes it out of Windows' list of apps, Start and what starts with Windows.
pub fn sign_off() {
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, APPS_KEY) };
    if let Some(d) = install::known(&FOLDERID_Programs) {
        let _ = std::fs::remove_file(d.join("Islet.lnk"));
    }
    crate::autostart::leave_former();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sk-former-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn islet(dir: &Path) {
        std::fs::create_dir_all(dir.join(DATA).join("clipboard")).unwrap();
        std::fs::write(dir.join(EXE), "old").unwrap();
        std::fs::write(dir.join(DATA).join("config.toml"), "theme").unwrap();
        std::fs::write(dir.join(DATA).join("clipboard").join("1"), "kept").unwrap();
    }

    fn has_all(dir: &Path) -> bool {
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        read(dir.join(DATA).join("config.toml")) == "theme" && read(dir.join(DATA).join("clipboard").join("1")) == "kept"
    }

    #[test]
    fn a_folder_called_islet_gets_the_new_name_and_another_keeps_its_own() {
        assert_eq!(home_for(Path::new(r"C:\Programs\Islet")), Path::new(r"C:\Programs\Skerrin"));
        assert_eq!(home_for(Path::new(r"D:\Tools\notch")), Path::new(r"D:\Tools\notch"));
    }

    #[test]
    fn everything_moves_along_and_nothing_of_islet_stays() {
        let d = folder("move");
        let old = d.join(NAME);
        islet(&old);
        assert!(is_at(&old));
        let home = move_home(&old);
        clear(&home);
        assert_eq!(home, d.join("Skerrin"));
        assert!(has_all(&home) && !home.join(EXE).exists() && !old.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_that_cant_move_works_where_it_is() {
        let d = folder("taken");
        let old = d.join(NAME);
        islet(&old);
        std::fs::create_dir_all(d.join("Skerrin")).unwrap();
        assert_eq!(move_home(&old), old);
        assert!(has_all(&old));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn installed_beside_it_takes_the_settings_unless_it_has_some() {
        let d = folder("bring");
        let (old, new) = (d.join(NAME), d.join("elsewhere"));
        islet(&old);
        std::fs::create_dir_all(&new).unwrap();
        bring_data(&old, &new).unwrap();
        clear(&old);
        assert!(has_all(&new) && !old.exists());
        islet(&old);
        std::fs::write(new.join(DATA).join("config.toml"), "mine").unwrap();
        bring_data(&old, &new).unwrap();
        assert_eq!(std::fs::read_to_string(new.join(DATA).join("config.toml")).unwrap(), "mine");
        copy_all(&old.join(DATA), &d.join("copied").join(DATA)).unwrap();
        assert!(has_all(&d.join("copied")), "from drive to drive");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn clearing_leaves_what_isnt_islets() {
        let d = folder("clear");
        islet(&d);
        std::fs::write(d.join("mine.txt"), "x").unwrap();
        clear(&d);
        assert!(d.join("mine.txt").exists() && has_all(&d) && !d.join(EXE).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
