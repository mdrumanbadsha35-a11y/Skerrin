//! Music: the media session (any app that publishes to Windows' media
//! controls — browsers, Spotify, media players), its timeline, and the panel.

pub mod browser;
pub mod captions;
pub mod empty;
pub mod lyrics;
pub mod panel;
pub mod session;
pub mod timeline;

/// What the music panel needs to know about the session being shown.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSnapshot {
    pub app_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    /// Whether the session reports Previous / Next track support via GSMTC
    /// `PlaybackInfo.Controls` (defaults to `true` when unavailable).
    pub can_prev: bool,
    pub can_next: bool,
    /// Whether it can be sent to another place in the track.
    pub can_seek: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// When `position_ms` was true, in `GetTickCount64` milliseconds.
    pub updated_at_ms: u64,
    pub rate: f64,
    /// Encoded thumbnail (PNG/JPEG), present when the track has art.
    pub art: Option<std::sync::Arc<Vec<u8>>>,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            playing: false,
            can_prev: true,
            can_next: true,
            can_seek: true,
            position_ms: 0,
            duration_ms: 0,
            updated_at_ms: 0,
            rate: 0.0,
            art: None,
        }
    }
}

/// Things the music panel can ask the session to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MusicAction {
    PlayPause,
    Next,
    Prev,
    /// Seek to a fraction (0..=1) of the track.
    Seek(f32),
}

/// "With the display's next frame", for whoever draws again.
pub const MARQUEE_FRAME_MS: u32 = 16;

