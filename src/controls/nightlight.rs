//! Night light. Windows keeps its on/off state in a CloudStore registry
//! blob and applies a change when a newer blob is written. The format is
//! undocumented, so anything that doesn't match it is left alone.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEY: windows::core::PCWSTR = windows::core::w!(
    r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate"
);

/// The value Windows writes before night light was ever turned on.
const NEVER_USED_LEN: usize = 13;
/// How long the state is that follows, up to the zeros at the end.
const LEN_AT: usize = 18;
const TAIL: [u8; 3] = [0x00; 3];
/// The state's parts: its beginning, "on" (left out when off), "by hand" (left
/// out when the schedule switched it), and what the time is written after.
const STATE: [u8; 4] = [0x43, 0x42, 0x01, 0x00];
const IS_ON: [u8; 2] = [0x10, 0x00];
const BY_HAND: [u8; 3] = [0xD0, 0x0A, 0x02];
const AT: [u8; 2] = [0xC6, 0x14];

/// Unsigned LEB128, as the blob stores its timestamps.
pub fn leb128(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

const HEAD: [u8; 10] = [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06];
const MID: [u8; 3] = [0x2A, 0x2B, 0x0E];

/// Whether the blob says night light is on; None for a format we don't know.
pub fn is_on(data: &[u8]) -> Option<bool> {
    if data.len() == NEVER_USED_LEN && data[..9] == HEAD[..9] {
        return Some(false);
    }
    if data.len() <= LEN_AT || data[..10] != HEAD || data[15..18] != MID {
        return None;
    }
    let state = data[LEN_AT + 1..].strip_suffix(&TAIL)?;
    if state.len() != usize::from(data[LEN_AT]) {
        return None;
    }
    let rest = state.strip_prefix(&STATE)?;
    let (on, rest) = rest.strip_prefix(&IS_ON).map_or((false, rest), |r| (true, r));
    let rest = rest.strip_prefix(&BY_HAND).unwrap_or(rest);
    // Only a time may follow: anything more would be lost when we write.
    let (last, time) = rest.strip_prefix(&AT)?.strip_suffix(&[0x00])?.split_last()?;
    (last & 0x80 == 0 && time.iter().all(|b| b & 0x80 != 0)).then_some(on)
}

/// A state blob saying `on`, stamped `unix_secs` (and `filetime` inside).
pub fn blob(on: bool, unix_secs: u64, filetime: u64) -> Vec<u8> {
    let mut b = HEAD.to_vec();
    b.extend(leb128(unix_secs));
    b.extend(MID);
    let mut state = STATE.to_vec();
    if on {
        state.extend(IS_ON);
    }
    state.extend(BY_HAND);
    state.extend(AT);
    state.extend(leb128(filetime));
    state.push(0x00);
    b.push(state.len() as u8);
    b.extend(state);
    b.extend(TAIL);
    b
}

/// The second a state blob was written in.
fn stamp(data: &[u8]) -> Option<u64> {
    let bytes = data.get(HEAD.len()..HEAD.len() + 5)?;
    Some(bytes.iter().enumerate().fold(0, |v, (i, b)| v | u64::from(b & 0x7F) << (7 * i)))
}

/// How long to wait so that a change made `now` is in a later second than the
/// `last` one: Windows takes only newer ones, and counts in seconds. A `last`
/// from the future (the clock was set back) isn't waited for.
fn pause(now: Duration, last: u64) -> Duration {
    if now.as_secs() == last { Duration::from_secs(last + 1) - now } else { Duration::ZERO }
}

/// The current state; None when the value is missing or unfamiliar.
pub fn read() -> Option<bool> {
    is_on(&stored()?)
}

fn stored() -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    let mut buf = vec![0u8; 256];
    let mut len = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, KEY, windows::core::w!("Data"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if r.is_err() {
        return None;
    }
    buf.truncate(len as usize);
    Some(buf)
}

/// Turns night light on or off. Refuses when the stored value isn't one
/// this code understands, so an unknown format is never overwritten.
pub fn set(on: bool) -> Result<(), String> {
    let Some(old) = stored().filter(|b| is_on(b).is_some()) else {
        return Err(k!("Night light can't be changed on this Windows build").into());
    };
    let unix = || SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string());
    if let Some(last) = stamp(&old) {
        std::thread::sleep(pause(unix()?, last));
    }
    let unix = unix()?;
    // FILETIME: 100 ns ticks since 1601.
    // From Windows' coarse clock: with a schedule on, it takes a time ahead of
    // that one, as the exact clock's is, for wrong and goes back.
    let t = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    let filetime = u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    let data = blob(on, unix.as_secs(), filetime);
    super::registry::write_bytes(KEY, windows::core::w!("Data"), &data)?;
    // Windows' own CloudStore sends this "store changed" ping when it saves;
    // without it Windows notices a direct write only later.
    super::system::publish_wnf(CLOUDSTORE_CHANGED, &[])
}

/// The empty notification Windows.CloudStore.dll publishes after a save.
const CLOUDSTORE_CHANGED: u64 = 0x1282_0D3A_A3BC_0875;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_unsigned_leb128() {
        assert_eq!(leb128(1_752_830_477), [0x8D, 0xA4, 0xE8, 0xC3, 0x06]);
        assert_eq!(leb128(5), [0x05]);
        assert_eq!(leb128(300), [0xAC, 0x02]);
    }

    #[test]
    fn two_changes_are_never_in_the_same_second() {
        let ts = 1_752_830_477;
        assert_eq!(stamp(&blob(true, ts, 1)), Some(ts));
        assert_eq!(stamp(&[1, 2, 3]), None);
        let at = |ms| Duration::from_secs(ts) + Duration::from_millis(ms);
        assert_eq!(pause(at(300), ts), Duration::from_millis(700));
        assert_eq!(pause(at(1000), ts), Duration::ZERO);
        assert_eq!(pause(at(0), ts + 60), Duration::ZERO);
    }

    #[test]
    fn the_never_used_value_reads_as_off() {
        let never = [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x2A, 0x00, 0x00, 0x00];
        assert_eq!(is_on(&never), Some(false));
        assert_eq!(is_on(&[1, 2, 3]), None);
    }

    #[test]
    fn a_state_the_schedule_switched_is_understood_too() {
        // As by hand, without the part that says so.
        let by_schedule = |on: bool| {
            let mut b = blob(on, 1_752_830_477, 133_960_000_000_000_000);
            let from = if on { 25 } else { 23 };
            assert_eq!(b.drain(from..from + 3).collect::<Vec<_>>(), BY_HAND);
            b[LEN_AT] -= 3;
            b
        };
        assert_eq!((is_on(&by_schedule(true)), by_schedule(true)[LEN_AT]), (Some(true), 0x12));
        assert_eq!((is_on(&by_schedule(false)), by_schedule(false)[LEN_AT]), (Some(false), 0x10));
    }

    #[test]
    fn a_state_with_anything_unknown_in_it_is_left_alone() {
        let good = blob(true, 1_752_830_477, 133_960_000_000_000_000);
        for cut in 14..good.len() {
            assert_eq!(is_on(&good[..cut]), None, "cut at {cut}");
        }
        let mut more = good.clone();
        more.splice(28..28, [0xCB, 0x1E]);
        assert_eq!(is_on(&more), None, "its length is wrong");
        more[LEN_AT] += 2;
        assert_eq!(is_on(&more), None, "a part that isn't known");
    }

    #[test]
    fn on_differs_from_off_by_the_state_byte_and_two_inserted_bytes() {
        let (ts, ft) = (1_752_830_477, 133_960_000_000_000_000);
        let on = blob(true, ts, ft);
        let off = blob(false, ts, ft);
        assert_eq!(is_on(&on), Some(true));
        assert_eq!(is_on(&off), Some(false));
        assert_eq!(&off[..10], [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06]);
        assert_eq!(&off[10..15], leb128(ts).as_slice());
        assert_eq!(&off[15..23], [0x2A, 0x2B, 0x0E, 0x13, 0x43, 0x42, 0x01, 0x00]);
        assert_eq!((on[LEN_AT], &on[23..25]), (0x15, &[0x10, 0x00][..]));
        let mut stripped = on.clone();
        stripped.drain(23..25);
        stripped[LEN_AT] = 0x13;
        assert_eq!(stripped, off);
        assert!(off.ends_with(&[0x00, 0x00, 0x00, 0x00]));
    }
}
