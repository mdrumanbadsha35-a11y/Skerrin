//! What the music bars dance to: the sound of the player itself.
//!
//! Windows hands over what one program plays (process loopback), so a message's
//! chime or a call doesn't move them; where the player can't be told by its
//! name, all that this PC plays. It is split into four ranges, from bass to
//! treble, thirty times a second, and forgotten at once: nothing is kept or
//! sent. It runs only while music plays and something shows the bars.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Error, HRESULT, IUnknown, Interface, Ref, Result, implement};

use super::panel::is_player;
use crate::events::{AppEvent, EventSender};
use crate::log;

/// How high each bar stands, from bass to treble (0 to 1).
pub type Beat = [f32; BANDS];
pub const BANDS: usize = 4;

/// Enough for everything up to 12 kHz; Windows converts it.
const RATE: u32 = 24_000;
/// So many samples are looked at together (43 ms), a power of two.
const WINDOW: usize = 1024;
/// And so often anew: thirty times a second.
const HOP: usize = RATE as usize / 30;
/// Where the ranges begin and end (Hz).
const EDGES: [f32; BANDS + 1] = [40.0, 160.0, 600.0, 2_500.0, 9_000.0];
/// From rest to full height, below the loudest of late (dB).
const RANGE_DB: f32 = 22.0;
/// How fast the loudest is forgotten (dB each time), so that a quiet song or a
/// player turned down dances as well; and what is too quiet to dance to.
const FORGET_DB: f32 = 0.1;
const FLOOR_DB: f32 = -62.0;
/// A bar falls slower than it rises, or it only flickers.
const FALL: f32 = 0.72;
/// So long without a sound, and the player is looked for anew: it may play
/// through another process by now.
const LOST: Duration = Duration::from_secs(3);
const WAIT_MS: u32 = 200;

/// Listens until it is dropped.
pub struct Hearing {
    /// Of which player.
    pub player: String,
    on: Arc<AtomicBool>,
}

impl Hearing {
    /// Tells `Beat` with every look, and `Deaf` when this PC doesn't let us.
    pub fn start(player: String, tx: EventSender) -> Hearing {
        let on = Arc::new(AtomicBool::new(true));
        let (going, who) = (on.clone(), player.clone());
        crate::net::spawn("music-hear", move || {
            while going.load(Ordering::Relaxed) {
                if let Err(e) = listen(&who, &going, &tx) {
                    log::debug(&format!("the music can't be heard: {e}"));
                    if going.load(Ordering::Relaxed) {
                        tx.send(AppEvent::Deaf(who));
                    }
                    return;
                }
            }
        });
        Hearing { player, on }
    }
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.on.store(false, Ordering::Relaxed);
    }
}

/// The process the player's sound comes from: one that is heard right now
/// before one that is only open.
fn source_of(player: &str) -> Option<u32> {
    let mut best: Option<(bool, f32, u32)> = None;
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let devices = all.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
        for d in 0..devices.GetCount().ok()? {
            let Ok(list) = devices.Item(d).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)).and_then(|m| m.GetSessionEnumerator()) else { continue };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(s) = list.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                let Ok(pid) = s.GetProcessId() else { continue };
                if !crate::taskmgr::sys::exe_path(pid).is_some_and(|exe| is_player(&exe, player)) {
                    continue;
                }
                let active = s.GetState().is_ok_and(|s| s == AudioSessionStateActive);
                let level = s.cast::<IAudioMeterInformation>().and_then(|m| m.GetPeakValue()).unwrap_or(0.0);
                if best.is_none_or(|(a, l, _)| (active, level) > (a, l)) {
                    best = Some((active, level, pid));
                }
            }
        }
    }
    best.map(|b| b.2)
}

/// Listens to where the player's sound comes from now; ends when that has been
/// silent for a while and is somewhere else, or when it isn't wanted any more.
fn listen(player: &str, going: &AtomicBool, tx: &EventSender) -> Result<()> {
    let source = source_of(player);
    let tap = Tap::open(source)?;
    let mut ear = Ear::default();
    let (mut heard, mut at_rest) = (Instant::now(), false);
    while going.load(Ordering::Relaxed) {
        let mut silent = true;
        // Without a sound Windows sends nothing, or only silence.
        if unsafe { WaitForSingleObject(tap.ready.0, WAIT_MS) }.0 != 0 {
            ear.quiet(RATE as usize * WAIT_MS as usize / 1000);
        } else {
            silent = !tap.read(&mut ear)?;
        }
        if !silent {
            heard = Instant::now();
        }
        while let Some(beat) = ear.next() {
            // Come to rest it is said once.
            let rest = beat.iter().all(|b| *b < 0.01);
            if !(rest && at_rest) {
                tx.send(AppEvent::Beat(if rest { [0.0; BANDS] } else { beat }));
            }
            at_rest = rest;
        }
        if heard.elapsed() > LOST {
            heard = Instant::now();
            if source_of(player) != source {
                return Ok(());
            }
        }
    }
    Ok(())
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Opened(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Opened_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// What a program plays, as it plays it.
struct Tap {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Event,
}

impl Tap {
    /// Of the process `pid` and those it started; None: of all but ourselves.
    fn open(pid: Option<u32>) -> Result<Tap> {
        let (target, mode) = match pid {
            Some(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
            None => (std::process::id(), PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
        };
        let mut what = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 { ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: target, ProcessLoopbackMode: mode } },
        };
        // Points at `what`, so Windows must not free it.
        let mut v = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_BLOB;
            inner.Anonymous.blob = BLOB { cbSize: size_of_val(&what) as u32, pBlobData: (&raw mut what).cast() };
            let (tx, rx) = channel();
            let opened: IActivateAudioInterfaceCompletionHandler = Opened(tx).into();
            let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*v), &opened)?;
            rx.recv_timeout(Duration::from_secs(3)).map_err(|_| Error::new(HRESULT(-1), "Windows didn't answer"))?;
            let (mut how, mut got) = (HRESULT(0), None::<IUnknown>);
            op.GetActivateResult(&mut how, &mut got)?;
            how.ok()?;
            let client: IAudioClient = got.ok_or_else(Error::empty)?.cast()?;
            // One channel of 32-bit floats.
            let format = WAVEFORMATEX { wFormatTag: 3, nChannels: 1, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * 4, nBlockAlign: 4, wBitsPerSample: 32, cbSize: 0 };
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200 * 10_000, 0, &format, None)?;
            let ready = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(ready.0)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Tap { client, capture, ready })
        }
    }

    /// Hands what has come to `ear`; whether there was a sound in it.
    fn read(&self, ear: &mut Ear) -> Result<bool> {
        let mut sound = false;
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    ear.quiet(n as usize);
                } else {
                    let all = std::slice::from_raw_parts(data.cast::<f32>(), n as usize);
                    sound |= all.iter().any(|s| s.abs() > 1e-5);
                    ear.take(all);
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        Ok(sound)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Turns sound into bars.
struct Ear {
    /// What hasn't been looked at in full yet.
    samples: Vec<f32>,
    /// The loudest of late in each range (dB), and where the bars stand.
    loudest: Beat,
    bars: Beat,
}

impl Default for Ear {
    fn default() -> Self {
        Ear { samples: Vec::new(), loudest: [FLOOR_DB + RANGE_DB; BANDS], bars: [0.0; BANDS] }
    }
}

impl Ear {
    fn take(&mut self, all: &[f32]) {
        self.samples.extend_from_slice(all);
        // Behind by more than this, the bars would dance to what is over.
        let late = self.samples.len().saturating_sub(WINDOW + 4 * HOP);
        self.samples.drain(..late);
    }

    fn quiet(&mut self, n: usize) {
        self.take(&vec![0.0; n.min(WINDOW + 4 * HOP)]);
    }

    /// The bars one step on; None until more has come.
    fn next(&mut self) -> Option<Beat> {
        if self.samples.len() < WINDOW {
            return None;
        }
        let now = loudness(&self.samples[..WINDOW]);
        self.samples.drain(..HOP);
        for (i, db) in now.into_iter().enumerate() {
            self.loudest[i] = (self.loudest[i] - FORGET_DB).max(db).max(FLOOR_DB + RANGE_DB);
            let up = ((db - self.loudest[i]) / RANGE_DB + 1.0).clamp(0.0, 1.0);
            self.bars[i] = up.max(self.bars[i] * FALL);
        }
        Some(self.bars)
    }
}

/// How loud each range is in these samples (dB, 0 for a full tone).
fn loudness(samples: &[f32]) -> Beat {
    let n = samples.len();
    let turn = std::f32::consts::TAU / n as f32;
    // Faded at both ends, or every tone would be heard in all ranges.
    let mut re: Vec<f32> = samples.iter().enumerate().map(|(i, s)| s * (0.5 - 0.5 * (turn * i as f32).cos())).collect();
    let mut im = vec![0.0; n];
    fourier(&mut re, &mut im);
    let step = RATE as f32 / n as f32;
    std::array::from_fn(|b| {
        let (from, to) = ((EDGES[b] / step).ceil() as usize, ((EDGES[b + 1] / step).ceil() as usize).min(n / 2));
        let power: f32 = (from..to).map(|k| re[k] * re[k] + im[k] * im[k]).sum();
        // A full tone has a quarter of the samples' number here, spread by the fading.
        10.0 * (power / (n as f32 * n as f32 * 0.09375)).max(1e-12).log10()
    })
}

/// The tones in it, in place (Cooley and Tukey's way); the length is a power of
/// two.
fn fourier(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        let turn = -std::f32::consts::PI / half as f32;
        for k in 0..half {
            let (s, c) = (turn * k as f32).sin_cos();
            for a in (k..n).step_by(2 * half) {
                let b = a + half;
                let (x, y) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                (re[a], im[a]) = (re[a] + x, im[a] + y);
            }
        }
        half *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, loud: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| loud * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    fn loudest(b: &Beat) -> usize {
        (0..BANDS).max_by(|x, y| b[*x].total_cmp(&b[*y])).unwrap()
    }

    #[test]
    fn a_tone_is_heard_in_its_own_range_only() {
        for (i, hz) in [80.0, 300.0, 1_200.0, 5_000.0].into_iter().enumerate() {
            let l = loudness(&tone(hz, 1.0, WINDOW));
            assert_eq!(loudest(&l), i, "{hz} Hz: {l:?}");
            assert!((-1.5..1.5).contains(&l[i]), "{hz} Hz is a full tone: {l:?}");
            assert!((0..BANDS).all(|o| o == i || l[o] < -25.0), "{hz} Hz: {l:?}");
        }
        assert!(loudness(&[0.0; WINDOW]).iter().all(|d| *d < -100.0));
    }

    /// The bars after so much sound.
    fn after(ear: &mut Ear, all: &[f32]) -> Beat {
        let mut last = ear.bars;
        for part in all.chunks(HOP) {
            ear.take(part);
            while let Some(b) = ear.next() {
                last = b;
            }
        }
        last
    }

    #[test]
    fn the_bars_rise_with_a_beat_and_fall_after_it() {
        let mut ear = Ear::default();
        let up = after(&mut ear, &tone(80.0, 0.5, RATE as usize / 2));
        assert!(up[0] > 0.9 && up[3] < 0.3, "{up:?}");
        let soon = after(&mut ear, &vec![0.0; WINDOW + HOP]);
        assert!(soon[0] < up[0] && soon[0] > 0.1, "it falls, and not at once: {soon:?}");
        let rest = after(&mut ear, &vec![0.0; RATE as usize]);
        assert!(rest.iter().all(|b| *b < 0.01), "{rest:?}");
    }

    #[test]
    fn a_quiet_song_dances_as_well_but_silence_doesnt() {
        let quiet = after(&mut Ear::default(), &tone(300.0, 0.02, RATE as usize));
        assert!(quiet[1] > 0.8, "{quiet:?}");
        let mut ear = Ear::default();
        after(&mut ear, &tone(300.0, 1.0, RATE as usize / 2));
        let later = after(&mut ear, &tone(300.0, 0.05, RATE as usize * 6));
        assert!(later[1] > 0.6, "turned down, it finds its measure again: {later:?}");
        let hiss = after(&mut Ear::default(), &tone(300.0, 0.0002, RATE as usize));
        assert!(hiss.iter().all(|b| *b < 0.05), "{hiss:?}");
    }

    #[test]
    fn what_comes_late_is_skipped() {
        let mut ear = Ear::default();
        ear.take(&vec![0.1; RATE as usize * 3]);
        assert!(std::iter::from_fn(|| ear.next()).count() <= 5);
    }

    /// A sound file of these samples, as `PlaySoundW` takes it.
    fn wav_of(all: &[i16]) -> Vec<u8> {
        let bytes = (all.len() * 2) as u32;
        let mut wav: Vec<u8> = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1u16, 1].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(RATE.to_le_bytes());
        wav.extend((RATE * 2).to_le_bytes());
        wav.extend([2u16, 16].iter().flat_map(|v| v.to_le_bytes()));
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        wav.extend(all.iter().flat_map(|s| s.to_le_bytes()));
        wav
    }

    /// A player for the running app to show: one second of bass, one of treble,
    /// one of silence, quietly, for `NP_SECS`. Copy the test program to
    /// `tonetest.exe` first, or it isn't found by its name.
    #[test]
    #[ignore = "plays quiet tones as a player of its own, to look at the bars"]
    fn live_a_player_to_look_at() {
        use windows::Media::{MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls};
        use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_LOOP, SND_MEMORY, SND_NODEFAULT};
        use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE, WS_OVERLAPPED};
        use windows::core::{HSTRING, PCWSTR, factory, w};
        let _ui = crate::ui_thread();
        let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Skerrin test"), WS_OVERLAPPED, 0, 0, 10, 10, None, None, None, None) }.unwrap();
        let c: SystemMediaTransportControls = unsafe { factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().unwrap().GetForWindow(h) }.unwrap();
        c.SetIsEnabled(true).unwrap();
        c.SetIsPlayEnabled(true).unwrap();
        c.SetIsPauseEnabled(true).unwrap();
        let show = c.DisplayUpdater().unwrap();
        show.SetType(MediaPlaybackType::Music).unwrap();
        show.MusicProperties().unwrap().SetTitle(&HSTRING::from("Skerrin test")).unwrap();
        show.Update().unwrap();
        let second = RATE as usize;
        let all: Vec<i16> = tone(80.0, 0.03, second).into_iter().chain(tone(5_000.0, 0.006, second)).chain(vec![0.0; second]).map(|s| (s * 32767.0) as i16).collect();
        let wav = wav_of(&all);
        assert!(unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_LOOP | SND_NODEFAULT) }.as_bool());
        c.SetPlaybackStatus(MediaPlaybackStatus::Playing).unwrap();
        let secs = std::env::var("NP_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(secs) {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = unsafe { PlaySoundW(PCWSTR::null(), None, Default::default()) };
    }

    /// Plays tones of its own, quietly, and hears itself.
    #[test]
    #[ignore = "plays four quiet tones for two seconds"]
    fn live_a_program_is_heard_in_the_right_ranges() {
        use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        use windows::core::PCWSTR;
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let part = RATE as usize / 2;
        let all: Vec<i16> = [80.0, 300.0, 1_200.0, 5_000.0].into_iter().flat_map(|hz| tone(hz, 0.03, part)).map(|s| (s * 32767.0) as i16).collect();
        let wav = wav_of(&all);
        let tap = Tap::open(Some(std::process::id())).unwrap();
        assert!(unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT) }.as_bool());
        let (mut ear, mut order) = (Ear::default(), Vec::new());
        let from = Instant::now();
        while from.elapsed() < Duration::from_millis(3200) {
            if unsafe { WaitForSingleObject(tap.ready.0, WAIT_MS) }.0 == 0 {
                tap.read(&mut ear).unwrap();
            }
            while let Some(b) = ear.next() {
                let top = loudest(&b);
                if b[top] > 0.8 && order.last() != Some(&top) {
                    println!("{} ms: {b:.2?}", from.elapsed().as_millis());
                    order.push(top);
                }
            }
        }
        assert_eq!(order, [0, 1, 2, 3], "bass first, treble last");
    }
}
