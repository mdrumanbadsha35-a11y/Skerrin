//! Media sessions from Windows' media controls (GSMTC): every app that shows
//! up in the Windows volume flyout — browser tabs, Spotify, media players.
//!
//! All WinRT work happens on threadpool/MTA threads; the UI thread only gets
//! `AppEvent::Media` snapshots and calls `act` for buttons (non-blocking).

use std::sync::{Arc, Mutex, Weak};

use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation, TypedEventHandler};
use windows::Media::MediaPlaybackAutoRepeatMode as Mode;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::core::Result;

use super::timeline::{ART_RETRIES, SessionState, art_retry_due, choose_art, pick_session, prefer};
use super::{MediaSnapshot, MusicAction, Repeat};
use crate::events::{AppEvent, EventSender};
use crate::log;

/// The player the island follows (`music.player`, #27); "" = the usual rule.
static PLAYER: Mutex<String> = Mutex::new(String::new());
/// Every player that had a session since Skerrin started, for Settings.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The running service, so a new choice shows at once.
static LIVE: Mutex<Option<Weak<Shared>>> = Mutex::new(None);

/// Follows `player` from now on ("" = the one playing).
pub fn set_player(player: &str) {
    let changed = PLAYER.lock().is_ok_and(|mut p| {
        let changed = *p != player;
        *p = player.to_string();
        changed
    });
    let live = LIVE.lock().ok().and_then(|l| l.clone());
    if let (true, Some(weak)) = (changed, live) {
        let spawned = std::thread::Builder::new().name("music-pick".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            refresh(&weak);
        });
        if let Err(e) = spawned {
            log::debug(&format!("music: {e}"));
        }
    }
}

/// The players seen with music since Skerrin started, oldest first.
pub fn players_seen() -> Vec<String> {
    SEEN.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Largest thumbnail we read (bytes); art is small, this guards odd sources.
const MAX_ART_BYTES: u32 = 4 * 1024 * 1024;
const TICKS_PER_MS: i64 = 10_000;

struct Tracked {
    session: Session,
    id: String,
    playing: bool,
    last_active_ms: u64,
    tokens: [i64; 3],
}

#[derive(Default)]
struct State {
    manager: Option<Manager>,
    sessions: Vec<Tracked>,
    /// The track the picture is for.
    art_key: Option<(String, String)>,
    art: Option<Arc<Vec<u8>>>,
    /// The last track's picture: a browser gives it a little longer.
    art_before: Option<Arc<Vec<u8>>>,
    /// Late-art lookups made for this track, and whether one is on its way.
    art_tries: u8,
    art_pending: bool,
    last_sent: Option<Option<MediaSnapshot>>,
    /// Last logged `(app_id, valid, can_prev, can_next)` to avoid log spam.
    last_caps_log: Option<(String, bool, bool, bool)>,
}

/// Wait between looks for art that arrives after the title.
const ART_RETRY_MS: u64 = 700;

/// The session buttons act on, kept apart so the UI never waits on `State`.
#[derive(Default)]
struct Shown {
    session: Option<Session>,
    can_prev: bool,
    can_next: bool,
    start_ticks: i64,
    duration_ms: u64,
}

struct Shared {
    tx: EventSender,
    state: Mutex<State>,
    shown: Mutex<Shown>,
}

pub struct MusicService {
    shared: Arc<Shared>,
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Converts a WinRT DateTime (100 ns since 1601, same as FILETIME) to tick ms.
fn datetime_to_tick_ms(universal: i64) -> u64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let now_ft = ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64;
    let now = now_ms();
    if universal <= 0 || universal > now_ft {
        return now;
    }
    now.saturating_sub(((now_ft - universal) / TICKS_PER_MS) as u64)
}

impl MusicService {
    pub fn start(tx: EventSender) -> Self {
        let shared = Arc::new(Shared { tx, state: Mutex::new(State::default()), shown: Mutex::new(Shown::default()) });
        let weak = Arc::downgrade(&shared);
        if let Ok(mut live) = LIVE.lock() {
            *live = Some(weak.clone());
        }
        let spawned = std::thread::Builder::new().name("music".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Err(e) = init(&weak) {
                log::debug(&format!("media sessions unavailable: {e}"));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("music thread failed: {e}"));
        }
        MusicService { shared }
    }

    /// Sends a button press to the shown session. Never blocks the caller.
    /// Returns `true` if a command was dispatched to Windows GSMTC.
    pub fn act(&self, a: MusicAction) -> bool {
        let Ok(shown) = self.shared.shown.lock() else { return false };
        let Some(s) = &shown.session else { return false };
        match a {
            MusicAction::Prev if !shown.can_prev => return false,
            MusicAction::Next if !shown.can_next => return false,
            _ => {}
        }
        let op: Result<IAsyncOperation<bool>> = match a {
            MusicAction::PlayPause => s.TryTogglePlayPauseAsync(),
            MusicAction::Next => s.TrySkipNextAsync(),
            MusicAction::Prev => s.TrySkipPreviousAsync(),
            MusicAction::Shuffle(on) => s.TryChangeShuffleActiveAsync(on),
            MusicAction::Repeat(r) => s.TryChangeAutoRepeatModeAsync(mode_of(r)),
            MusicAction::Seek(f) => {
                let ms = (f.clamp(0.0, 1.0) as f64 * shown.duration_ms as f64) as i64;
                s.TryChangePlaybackPositionAsync(shown.start_ticks + ms * TICKS_PER_MS)
            }
        };
        drop(shown);
        match op {
            Ok(op) => {
                let weak = Arc::downgrade(&self.shared);
                let _ = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |done, status| {
                    let accepted = status == AsyncStatus::Completed
                        && done.as_ref().and_then(|d| d.GetResults().ok()).unwrap_or(false);
                    if !accepted {
                        log::debug(&format!("media action {a:?} was not accepted by the session ({status:?})"));
                        let w = weak.clone();
                        crate::net::spawn("music-sync", move || force_refresh(&w));
                    }
                    Ok(())
                }));
                true
            }
            Err(e) => {
                log::debug(&format!("media action {a:?} failed: {e}"));
                let weak = Arc::downgrade(&self.shared);
                crate::net::spawn("music-sync", move || force_refresh(&weak));
                false
            }
        }
    }
}

impl Drop for MusicService {
    fn drop(&mut self) {
        if let Ok(mut st) = self.shared.state.lock() {
            for t in st.sessions.drain(..) {
                unsubscribe(&t);
            }
            if let Some(m) = st.manager.take() {
                drop(m);
            }
        }
    }
}

fn init(weak: &Weak<Shared>) -> Result<()> {
    let manager = Manager::RequestAsync()?.join()?;
    let w = weak.clone();
    manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        refresh(&w);
        Ok(())
    }))?;
    let w = weak.clone();
    manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        refresh(&w);
        Ok(())
    }))?;
    if let Some(shared) = weak.upgrade() {
        if let Ok(mut st) = shared.state.lock() {
            st.manager = Some(manager);
        }
    }
    refresh(weak);
    Ok(())
}

fn subscribe(session: &Session, weak: &Weak<Shared>) -> [i64; 3] {
    let mk = || {
        let w = weak.clone();
        move || refresh(&w)
    };
    let a = mk();
    let b = mk();
    let c = mk();
    [
        session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            a();
            Ok(())
        })),
        session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            b();
            Ok(())
        })),
        session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            c();
            Ok(())
        })),
    ]
    .map(|r| r.unwrap_or(0))
}

fn unsubscribe(t: &Tracked) {
    let [a, b, c] = t.tokens;
    let _ = t.session.RemoveMediaPropertiesChanged(a);
    let _ = t.session.RemovePlaybackInfoChanged(b);
    let _ = t.session.RemoveTimelinePropertiesChanged(c);
}

fn mode_of(r: Repeat) -> Mode {
    match r {
        Repeat::Off => Mode::None,
        Repeat::List => Mode::List,
        Repeat::Track => Mode::Track,
    }
}

fn repeat_of(m: Mode) -> Repeat {
    match m {
        Mode::List => Repeat::List,
        Mode::Track => Repeat::Track,
        _ => Repeat::Off,
    }
}

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|st| st == Status::Playing).unwrap_or(false)
}

/// Re-reads all sessions and forces an authoritative snapshot to the UI,
/// used when an async GSMTC command is rejected so optimistic local UI state
/// never stays out of sync.
fn force_refresh(weak: &Weak<Shared>) {
    if let Some(shared) = weak.upgrade()
        && let Ok(mut st) = shared.state.lock()
    {
        st.last_sent = None;
    }
    refresh(weak);
}

/// Re-reads all sessions, picks one, and sends a snapshot if anything changed.
fn refresh(weak: &Weak<Shared>) {
    let Some(shared) = weak.upgrade() else { return };
    let Ok(mut st) = shared.state.lock() else { return };
    let Some(manager) = st.manager.clone() else { return };
    let now = now_ms();

    // Sync the tracked list with the manager's sessions.
    let list: Vec<Session> = manager.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
    let mut kept = Vec::with_capacity(list.len());
    let mut old = std::mem::take(&mut st.sessions);
    for s in list {
        let t = match old.iter().position(|t| t.session == s) {
            Some(i) => old.swap_remove(i),
            None => Tracked {
                id: s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default(),
                tokens: subscribe(&s, weak),
                session: s,
                playing: false,
                last_active_ms: now,
            },
        };
        kept.push(t);
    }
    for gone in &old {
        unsubscribe(gone);
    }
    for t in &mut kept {
        let playing = is_playing(&t.session);
        if playing && !t.playing {
            t.last_active_ms = now;
        }
        t.playing = playing;
    }
    st.sessions = kept;
    if let Ok(mut seen) = SEEN.lock() {
        for t in &st.sessions {
            if !t.id.is_empty() && !seen.iter().any(|s| s.eq_ignore_ascii_case(&t.id)) {
                seen.push(t.id.clone());
            }
        }
    }

    let current = manager.GetCurrentSession().ok().and_then(|s| st.sessions.iter().position(|t| t.session == s));
    let current_id = current.map(|i| st.sessions[i].id.clone());
    let states: Vec<SessionState> = st
        .sessions
        .iter()
        .map(|t| SessionState { id: t.id.clone(), playing: t.playing, last_active_ms: t.last_active_ms })
        .collect();
    // Prefer exactly Windows' current session object when ids repeat (browser tabs).
    let player = PLAYER.lock().map(|p| p.clone()).unwrap_or_default();
    let pick = prefer(&states, &player).or_else(|| {
        pick_session(&states, current_id.as_deref()).map(|i| if !states[i].playing && current.is_some() { current.unwrap_or(i) } else { i })
    });

    let snap = pick.and_then(|i| snapshot(&mut st, i));
    if let Ok(mut shown) = shared.shown.lock() {
        *shown = match (&snap, pick) {
            (Some(s), Some(i)) => Shown {
                session: Some(st.sessions[i].session.clone()),
                can_prev: s.can_prev,
                can_next: s.can_next,
                start_ticks: st.sessions[i]
                    .session
                    .GetTimelineProperties()
                    .and_then(|t| t.StartTime())
                    .map(|t| t.duration)
                    .unwrap_or(0),
                duration_ms: s.duration_ms,
            },
            _ => Shown::default(),
        };
    }
    let retry = snap.is_some() && wants_art_retry(&mut st);
    let changed = st.last_sent.as_ref() != Some(&snap);
    if changed {
        st.last_sent = Some(snap.clone());
    }
    drop(st);
    if changed {
        shared.tx.send(AppEvent::Media(snap));
    }
    if retry {
        let w = weak.clone();
        let spawned = std::thread::Builder::new().name("music-art".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ART_RETRY_MS));
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Some(shared) = w.upgrade()
                && let Ok(mut st) = shared.state.lock()
            {
                st.art_pending = false;
            }
            refresh(&w);
        });
        if let Err(e) = spawned {
            log::debug(&format!("art retry thread failed: {e}"));
            if let Ok(mut st) = shared.state.lock() {
                st.art_pending = false;
            }
        }
    }
}

/// Counts a late-art lookup for the shown track, one at a time.
fn wants_art_retry(st: &mut State) -> bool {
    let due = !st.art_pending && art_retry_due(st.art_tries);
    if due {
        st.art_tries += 1;
        st.art_pending = true;
    }
    due
}

/// Apple Music for Windows puts "Artist — Album" in the artist and leaves
/// the album empty, which hides the song from the lyrics search. Only spaced
/// em or en dashes split it, so a name like "AC-DC" stays whole.
const APPLE_MUSIC_ID: &str = "applemusic";
const APPLE_SEPARATORS: [&str; 2] = [" \u{2014} ", " \u{2013} "];

/// The artist and album, told apart when the app ran them together.
fn artist_and_album(app_id: &str, artist: &str, album: &str) -> (String, String) {
    let whole = (artist.to_string(), album.to_string());
    if !album.is_empty() || !app_id.to_ascii_lowercase().contains(APPLE_MUSIC_ID) {
        return whole;
    }
    APPLE_SEPARATORS
        .iter()
        .find_map(|sep| artist.split_once(sep))
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .filter(|(a, _)| !a.is_empty())
        .unwrap_or(whole)
}

fn snapshot(st: &mut State, i: usize) -> Option<MediaSnapshot> {
    let t = &st.sessions[i];
    let props = t.session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
    let album = props.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
    let (artist, album) = artist_and_album(&t.id, &artist, &album);
    let info = t.session.GetPlaybackInfo().ok();
    let controls = info.as_ref().and_then(|p| p.Controls().ok());
    let (controls_valid, can_prev, can_next, can_seek) = match &controls {
        Some(c) => {
            let play = c.IsPlayEnabled().unwrap_or(false);
            let pause = c.IsPauseEnabled().unwrap_or(false);
            let toggle = c.IsPlayPauseToggleEnabled().unwrap_or(false);
            let stop = c.IsStopEnabled().unwrap_or(false);
            let prev = c.IsPreviousEnabled().ok();
            let next = c.IsNextEnabled().ok();
            let any_flag = play || pause || toggle || stop || prev.unwrap_or(false) || next.unwrap_or(false);
            if any_flag {
                (true, prev.unwrap_or(true), next.unwrap_or(true), c.IsPlaybackPositionEnabled().unwrap_or(true))
            } else {
                // Session has not populated transport capabilities yet: fall back safely.
                (false, true, true, true)
            }
        }
        None => (false, true, true, true),
    };
    // A player that doesn't say how it stands has it off.
    let shuffle = controls.as_ref().filter(|c| c.IsShuffleEnabled().unwrap_or(false)).map(|_| info.as_ref().and_then(|p| p.IsShuffleActive().ok()).and_then(|r| r.Value().ok()).unwrap_or(false));
    let repeat = controls.as_ref().filter(|c| c.IsRepeatEnabled().unwrap_or(false)).map(|_| info.as_ref().and_then(|p| p.AutoRepeatMode().ok()).and_then(|r| r.Value().ok()).map_or(Repeat::Off, repeat_of));
    let caps_key = (t.id.clone(), controls_valid, can_prev, can_next);
    if st.last_caps_log.as_ref() != Some(&caps_key) {
        log::debug(&format!(
            "media controls [{}]: valid={controls_valid} prev={can_prev} next={can_next} seek={can_seek}",
            t.id
        ));
        st.last_caps_log = Some(caps_key);
    }
    let rate = info.as_ref().and_then(|p| p.PlaybackRate().ok()).and_then(|r| r.Value().ok()).unwrap_or(1.0);
    let (position_ms, duration_ms, updated_at_ms) = match t.session.GetTimelineProperties() {
        Ok(tl) => {
            let start = tl.StartTime().map(|d| d.duration).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.duration).unwrap_or(0);
            let pos = tl.Position().map(|d| d.duration).unwrap_or(0);
            let upd = tl.LastUpdatedTime().map(|d| d.universal_time).unwrap_or(0);
            (
                ((pos - start).max(0) / TICKS_PER_MS) as u64,
                ((end - start).max(0) / TICKS_PER_MS) as u64,
                datetime_to_tick_ms(upd),
            )
        }
        Err(_) => (0, 0, now_ms()),
    };
    let playing = t.playing;
    let app_id = t.id.clone();

    let key = (title.clone(), artist.clone());
    if st.art_key.as_ref() != Some(&key) {
        st.art_before = st.art.take().or(st.art_before.take());
        st.art_key = Some(key);
        st.art_tries = 0;
    }
    // Apps often send the title first and the thumbnail a moment later, so
    // it is read again until the last late look.
    if st.art_tries <= ART_RETRIES {
        let settled = st.art_tries == ART_RETRIES && !st.art_pending;
        let read = read_thumbnail(&props).map(Arc::new);
        st.art = choose_art(read, st.art.take(), st.art_before.as_ref(), settled);
        if settled {
            st.art_tries += 1;
        }
    }
    Some(MediaSnapshot {
        app_id,
        title,
        artist,
        album,
        playing,
        can_prev,
        can_next,
        can_seek,
        shuffle,
        repeat,
        position_ms,
        duration_ms,
        updated_at_ms,
        rate,
        art: st.art.clone(),
    })
}

fn read_thumbnail(props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u8>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ART_BYTES as u64 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let n = reader.LoadAsync(size as u32).ok()?.join().ok()?;
    let mut buf = vec![0u8; n as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE: &str = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";

    #[test]
    fn apple_music_artist_and_album_are_told_apart() {
        // Apple Music for Windows sends "Artist — Album" as the artist and
        // leaves the album empty.
        let got = artist_and_album(APPLE, "Queen \u{2014} A Night at the Opera", "");
        assert_eq!(got, ("Queen".to_string(), "A Night at the Opera".to_string()));
        let got = artist_and_album(APPLE, "Queen \u{2013} Jazz", "");
        assert_eq!(got, ("Queen".to_string(), "Jazz".to_string()));
    }

    #[test]
    fn other_artists_and_apps_are_left_as_they_are() {
        let keep = |id: &str, a: &str, b: &str| artist_and_album(id, a, b) == (a.to_string(), b.to_string());
        assert!(keep(APPLE, "AC-DC", ""));
        assert!(keep(APPLE, "Queen \u{2014} Live", "Live Killers"));
        assert!(keep("Spotify.exe", "Queen \u{2014} Jazz", ""));
    }

    /// A player of its own, silent, that lets others switch shuffle and repeat.
    #[test]
    #[ignore = "shows a player of its own to Windows for a moment"]
    fn live_shuffle_and_repeat_reach_a_player_and_come_back() {
        use windows::Media::{AutoRepeatModeChangeRequestedEventArgs, MediaPlaybackStatus, MediaPlaybackType, ShuffleEnabledChangeRequestedEventArgs, SystemMediaTransportControls};
        use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE, WS_OVERLAPPED};
        use windows::core::{HSTRING, factory, w};
        let _ui = crate::ui_thread();
        let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Skerrin test"), WS_OVERLAPPED, 0, 0, 10, 10, None, None, None, None) }.unwrap();
        let interop = factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().unwrap();
        let c: SystemMediaTransportControls = unsafe { interop.GetForWindow(h) }.unwrap();
        c.SetIsEnabled(true).unwrap();
        c.SetIsPlayEnabled(true).unwrap();
        c.SetIsPauseEnabled(true).unwrap();
        c.ShuffleEnabledChangeRequested(&TypedEventHandler::<SystemMediaTransportControls, ShuffleEnabledChangeRequestedEventArgs>::new(|c, e| {
            if let (Some(c), Some(e)) = (c.as_ref(), e.as_ref()) { c.SetShuffleEnabled(e.RequestedShuffleEnabled()?)?; }
            Ok(())
        })).unwrap();
        c.AutoRepeatModeChangeRequested(&TypedEventHandler::<SystemMediaTransportControls, AutoRepeatModeChangeRequestedEventArgs>::new(|c, e| {
            if let (Some(c), Some(e)) = (c.as_ref(), e.as_ref()) { c.SetAutoRepeatMode(e.RequestedAutoRepeatMode()?)?; }
            Ok(())
        })).unwrap();
        c.SetShuffleEnabled(false).unwrap();
        c.SetAutoRepeatMode(Mode::None).unwrap();
        let show = c.DisplayUpdater().unwrap();
        show.SetType(MediaPlaybackType::Music).unwrap();
        show.MusicProperties().unwrap().SetTitle(&HSTRING::from("Skerrin test")).unwrap();
        show.Update().unwrap();
        c.SetPlaybackStatus(MediaPlaybackStatus::Playing).unwrap();
        let (tx, rx) = EventSender::new(Default::default());
        let service = MusicService::start(tx);
        // Until the snapshot of our player says so.
        let until = |want: (Option<bool>, Option<Repeat>)| {
            let from = std::time::Instant::now();
            let mut last = None;
            while from.elapsed().as_secs() < 6 {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                while let Ok(e) = rx.try_recv() {
                    if let AppEvent::Media(Some(s)) = e && s.title == "Skerrin test" {
                        last = Some((s.shuffle, s.repeat));
                    }
                }
                if last == Some(want) {
                    println!("{want:?} after {} ms", from.elapsed().as_millis());
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("wanted {want:?}, last {last:?}");
        };
        until((Some(false), Some(Repeat::Off)));
        assert!(service.act(MusicAction::Shuffle(true)));
        until((Some(true), Some(Repeat::Off)));
        assert!(service.act(MusicAction::Repeat(Repeat::List)));
        until((Some(true), Some(Repeat::List)));
        assert!(service.act(MusicAction::Repeat(Repeat::Track)));
        until((Some(true), Some(Repeat::Track)));
    }
}
