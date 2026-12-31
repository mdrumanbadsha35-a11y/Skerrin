//! The clipboard panel: a scrolling strip of cards (text, links, pictures,
//! files) with tabs, search, pin, delete, copy back and drag out.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::System::Ole::DROPEFFECT_COPY;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE};

use super::dragout::{self, DragPayload};
use super::imaging;
use crate::i18n::{tr, trf};
use super::store::{ClipItem, ClipKind, ClipStore, MAX_IMAGE_BYTES, MAX_IMAGE_DIR_BYTES, accept_text, classify_text, prune_images};
use super::watch::{self, Captured, Payload};
use crate::config::Rgba;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::device::RenderDevice;
use crate::render::image::{decode_bitmap, decode_original_bitmap, exe_icon};
use crate::ui::field::{Field, Keyboard};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 26.0;
const CARD_W: f32 = 132.0;
const CARD_GAP: f32 = 10.0;
const CARD_R: f32 = 14.0;
const FOOT_H: f32 = 26.0;
const SEARCH_W: f32 = 150.0;
const THUMB_PX: u32 = 512;
const MAX_THUMBS: usize = 24;
const SAVE_EVERY_MS: u64 = 1000;
/// How long the bin waits for the confirming second click.
const CLEAR_CONFIRM_MS: u64 = 3000;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const WHEEL_STEP: f32 = 60.0;
/// Outer bottom gutter so the horizontal overlay scrollbar sits cleanly below
/// card borders and footers instead of overlapping footer controls.
const SCROLL_GUTTER: f32 = 10.0;
/// Trailing scroll room when the strip overflows, so the final card scrolls
/// completely clear of the right clip boundary.
const TRAILING_PAD: f32 = 12.0;
/// Duration of the smooth full-island preview open/close animation (seconds).
const PREVIEW_ANIM_SECS: f32 = 0.18;
/// Vertical wheel step (DIP) inside the expanded text preview.
const TEXT_PREVIEW_WHEEL_STEP: f32 = 48.0;

const GLYPH_TEXT: char = '\u{E8A5}';
const GLYPH_LINK: char = '\u{E71B}';
const GLYPH_IMAGE: char = '\u{EB9F}';
const GLYPH_FILES: char = '\u{E8B7}';
const GLYPH_PIN: char = '\u{E718}';
/// "Blocked": keep no more copies from this app.
const GLYPH_SKIP_APP: char = '\u{E733}';
const GLYPH_PINNED: char = '\u{E840}';
const GLYPH_DELETE: char = '\u{E74D}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_RECORD: char = '\u{E768}';
const GLYPH_EMPTY: char = '\u{E77F}';
const GLYPH_LOCK: char = '\u{E72E}';

const TABS: [(&str, Option<ClipKind>); 5] = [
    (k!("All"), None),
    (k!("Text"), Some(ClipKind::Text)),
    (k!("Links"), Some(ClipKind::Link)),
    (k!("Images"), Some(ClipKind::Image)),
    (k!("Files"), Some(ClipKind::Files)),
];

#[derive(Clone, Debug, PartialEq)]
pub enum ClipAction {
    Tab(Option<ClipKind>),
    FocusSearch,
    Copy(u64),
    /// Hit region covering the full-island preview (right-click closes it).
    ClosePreview,
    Pin(u64, bool),
    Delete(u64),
    ClearUnpinned,
    TogglePause,
    /// Keep no more copies from the app item `0` came from (#22).
    SkipApp(u64),
    DragStart(u64),
}

/// Short "how long ago" for a card footer.
pub fn relative_time(now_ms: i64, at_ms: i64) -> String {
    let s = (now_ms - at_ms).max(0) / 1000;
    match s {
        0..60 => tr("now").into(),
        60..3600 => trf("{}m", &[&(s / 60)]),
        3600..86_400 => trf("{}h", &[&(s / 3600)]),
        _ => trf("{}d", &[&(s / 86_400)]),
    }
}

/// Total scrollable width of the card strip, adding `trailing` breathing room
/// only when the cards actually overflow `view` so fitting strips never show a
/// spurious scrollbar and overflowing strips reveal the final card cleanly.
pub fn strip_content_width(count: usize, card: f32, gap: f32, view: f32, trailing: f32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let bare = count as f32 * (card + gap) - gap;
    if bare > view { bare + trailing } else { bare }
}

/// Keeps the strip's scroll offset between the first and last card.
#[cfg(test)]
pub fn clamp_scroll(offset: f32, count: usize, card: f32, gap: f32, view: f32) -> f32 {
    let content = strip_content_width(count, card, gap, view, 0.0);
    offset.clamp(0.0, (content - view).max(0.0))
}

/// Keeps the strip's scroll offset within bounds including trailing padding.
pub fn clamp_scroll_padded(offset: f32, count: usize, card: f32, gap: f32, view: f32, trailing: f32) -> f32 {
    let content = strip_content_width(count, card, gap, view, trailing);
    offset.clamp(0.0, (content - view).max(0.0))
}

/// The bin clears only on a second click made soon after the first.
pub fn clear_confirmed(armed_at: Option<u64>, now: u64) -> bool {
    armed_at.is_some_and(|t| now.saturating_sub(t) <= CLEAR_CONFIRM_MS)
}

/// The host of a link, for the card's headline.
pub fn link_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn dir_path() -> PathBuf {
    crate::config::data_dir().join("clipboard")
}

/// Builds an image filename for a newly captured image. While saved history is
/// still loading, uses a boot-scoped name that cannot collide with existing
/// `{id}.png` files in `images/`.
fn image_file_name(id: u64, loaded: bool, boot_tag: u64) -> String {
    if loaded {
        format!("{id}.png")
    } else {
        format!("boot-{boot_tag}-{id}.png")
    }
}

/// Re-keys map entries according to `(old_id, new_id)` pairs safely even when
/// old and new key ranges overlap.
fn rekey_map<V>(map: &mut HashMap<u64, V>, pairs: &[(u64, u64)]) {
    let mut moved: Vec<(u64, V)> = Vec::new();
    for &(old_id, new_id) in pairs {
        if old_id != new_id
            && let Some(v) = map.remove(&old_id)
        {
            moved.push((new_id, v));
        }
    }
    for (new_id, v) in moved {
        map.insert(new_id, v);
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Fits a `px` image inside `r` while preserving its aspect ratio, centering
/// it, and never upscaling small source images beyond 1:1 physical pixels.
fn fitted_image(px: (u32, u32), r: RectF, scale: f32) -> RectF {
    let s = scale.max(1.0);
    let own = (px.0.max(1) as f32 / s, px.1.max(1) as f32 / s);
    let k = (r.w / own.0).min(r.h / own.1).min(1.0);
    let (w, h) = (own.0 * k, own.1 * k);
    RectF { x: r.x + (r.w - w) / 2.0, y: r.y + (r.h - h) / 2.0, w, h }
}

/// Payload shown in full-island expanded preview mode.
enum PreviewContent {
    Image {
        /// Decoded original full-resolution bitmap (`None` when missing/corrupted).
        bitmap: Option<ID2D1Bitmap1>,
    },
    Text {
        text: String,
        scroll: f32,
        /// Cached `(width_tenths, layout, content_height)` to avoid relayout on scroll frames.
        layout: Option<(u32, IDWriteTextLayout, f32)>,
    },
}

/// Active full-island image or text preview with smooth open/close animation.
struct ExpandedPreview {
    id: u64,
    content: PreviewContent,
    closing: bool,
    anim_start: Instant,
    anim_from: f32,
}

impl ExpandedPreview {
    fn progress(&self, now: Instant) -> f32 {
        let target = if self.closing { 0.0 } else { 1.0 };
        if !crate::ui::hover::animations_on() {
            return target;
        }
        let u = (now.saturating_duration_since(self.anim_start).as_secs_f32() / PREVIEW_ANIM_SECS).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - u).powi(3);
        self.anim_from + (target - self.anim_from) * ease
    }

    fn anim_done(&self, now: Instant) -> bool {
        !crate::ui::hover::animations_on()
            || now.saturating_duration_since(self.anim_start).as_secs_f32() >= PREVIEW_ANIM_SECS
    }
}

pub struct ClipPanel {
    base_dir: PathBuf,
    store: ClipStore,
    next_id: u64,
    tab: Option<ClipKind>,
    search: Field,
    paused: bool,
    scroll: f32,
    thumbs: HashMap<u64, ID2D1Bitmap1>,
    dirty: bool,
    last_save: u64,
    max_items: usize,
    /// When the bin was clicked once; a second click soon after clears.
    clear_armed: Option<u64>,
    open: bool,
    /// True once `history.json` has finished background loading and been merged.
    loaded: bool,
    /// True if ClearUnpinned was confirmed before initial history loaded.
    cleared_unpinned_before_load: bool,
    /// Apps skipped via SkipApp before initial history loaded.
    skipped_apps_before_load: Vec<String>,
    /// Unique per-instance tag for collision-free pre-load image filenames.
    boot_tag: u64,
    /// Active expanded full-island preview (image or text).
    preview: Option<ExpandedPreview>,
    /// Holds keyboard focus while expanded preview is open so Escape closes it.
    preview_keys: Keyboard,
}

impl ClipPanel {
    /// Starts loading `history.json` (and DPAPI-unsealing private entries) on a
    /// one-shot background worker and returns a pending panel immediately.
    pub fn new(tx: EventSender, max_items: usize) -> Self {
        let base_dir = dir_path();
        let path = base_dir.join("history.json");
        let images = base_dir.join("images");
        crate::net::spawn("clipboard-load", move || {
            let _ = std::fs::create_dir_all(&images);
            let loaded = ClipStore::load(&path, max_items).items;
            tx.send(AppEvent::ClipboardLoaded(loaded));
        });
        Self::pending_in(base_dir, max_items)
    }

    fn pending_in(base_dir: PathBuf, max_items: usize) -> Self {
        let boot_tag = (now_unix_ms() as u64) ^ (u64::from(std::process::id()) << 32);
        ClipPanel {
            base_dir,
            store: ClipStore::new(max_items),
            next_id: 1,
            tab: None,
            search: Field::default(),
            paused: false,
            scroll: 0.0,
            thumbs: HashMap::new(),
            dirty: false,
            last_save: 0,
            max_items,
            clear_armed: None,
            open: false,
            loaded: false,
            cleared_unpinned_before_load: false,
            skipped_apps_before_load: Vec::new(),
            boot_tag,
            preview: None,
            preview_keys: Keyboard::default(),
        }
    }

    fn history_path(&self) -> PathBuf {
        self.base_dir.join("history.json")
    }

    fn images_dir(&self) -> PathBuf {
        self.base_dir.join("images")
    }

    fn boot_prefix(&self) -> String {
        format!("boot-{}-", self.boot_tag)
    }

    fn save(&mut self, force: bool) {
        // Never overwrite existing saved history before background loading finishes.
        if !self.loaded || !self.dirty || (!force && tick_ms().saturating_sub(self.last_save) < SAVE_EVERY_MS) {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&self.base_dir) {
            log::debug(&format!("clipboard dir failed: {e}"));
            return;
        }
        if let Err(e) = self.store.save(&self.history_path()) {
            log::debug(&format!("clipboard save failed: {e}"));
            return;
        }
        self.dirty = false;
        self.last_save = tick_ms();
    }

    fn delete_files(&mut self, files: Vec<String>) {
        if files.is_empty() {
            return;
        }
        let images = self.images_dir();
        let boot_prefix = self.boot_prefix();
        for f in files {
            // While history is still loading, never delete any file that might
            // belong to saved history on disk.
            if !self.loaded && !f.starts_with(&boot_prefix) {
                continue;
            }
            let _ = std::fs::remove_file(images.join(&f));
        }
    }

    /// Keeps the picture folder under its size cap.
    fn prune_image_dir(&mut self) {
        if !self.loaded {
            return;
        }
        let images = self.images_dir();
        let sizes: Vec<(String, u64, bool, i64)> = self
            .store
            .items
            .iter()
            .filter_map(|i| {
                let f = i.image_file.clone()?;
                let len = std::fs::metadata(images.join(&f)).map(|m| m.len()).unwrap_or(0);
                Some((f, len, i.pinned, i.at_ms))
            })
            .collect();
        for f in prune_images(&sizes, MAX_IMAGE_DIR_BYTES) {
            if let Some(i) = self.store.items.iter().find(|i| i.image_file.as_deref() == Some(f.as_str())) {
                let id = i.id;
                self.store.remove(id);
                self.thumbs.remove(&id);
            }
            let _ = std::fs::remove_file(images.join(&f));
        }
    }

    /// Merges disk-loaded history into this panel, re-keying any early
    /// thumbnails, cleaning up dropped images, persisting deferred changes, and
    /// loading visible thumbnails if the tab is currently open.
    fn merge_loaded(&mut self, loaded: Vec<ClipItem>, max_items: usize, dev: Option<&RenderDevice>) {
        self.max_items = max_items;
        let had_pending_changes = self.dirty
            || self.cleared_unpinned_before_load
            || !self.skipped_apps_before_load.is_empty()
            || !self.store.items.is_empty();
        let cleared = std::mem::take(&mut self.cleared_unpinned_before_load);
        let skipped = std::mem::take(&mut self.skipped_apps_before_load);
        let res = self.store.merge_loaded(loaded, self.max_items, cleared, &skipped);
        rekey_map(&mut self.thumbs, &res.rekeyed_ids);
        self.thumbs.retain(|id, _| self.store.items.iter().any(|i| i.id == *id));
        if let Some(prev) = &mut self.preview {
            if let Some(&(_, new_id)) = res.rekeyed_ids.iter().find(|&&(old_id, _)| old_id == prev.id) {
                prev.id = new_id;
            }
            if !self.store.items.iter().any(|i| i.id == prev.id) {
                self.finish_close_preview();
            }
        }
        self.next_id = res.next_id;
        self.loaded = true;
        self.delete_files(res.dropped_images);
        if had_pending_changes {
            self.prune_image_dir();
            self.dirty = true;
            self.save(true);
        }
        if self.open
            && let Some(dev) = dev
        {
            let ids: Vec<u64> = self.store.items.iter().take(MAX_THUMBS).map(|i| i.id).collect();
            for id in ids {
                self.load_thumb(id, dev);
            }
        }
    }

    fn item(&self, id: u64, kind: ClipKind) -> ClipItem {
        ClipItem { id, kind, text: None, files: vec![], image_file: None, pinned: false, at_ms: now_unix_ms(), private: false, app: None }
    }

    fn capture(&mut self, c: Captured, private: bool, app: Option<String>, dev: Option<&RenderDevice>) {
        let id = self.next_id;
        let item = match c {
            Captured::Files(files) => ClipItem { files, ..self.item(id, ClipKind::Files) },
            Captured::Text(t) if accept_text(&t) => ClipItem { kind: classify_text(&t), text: Some(t), ..self.item(id, ClipKind::Text) },
            Captured::Text(_) => return,
            Captured::Image(bytes) => {
                let png = match imaging::to_png(&bytes) {
                    Ok(p) if p.len() <= MAX_IMAGE_BYTES => p,
                    Ok(_) => return,
                    Err(e) => {
                        log::debug(&format!("clipboard image skipped: {e}"));
                        return;
                    }
                };
                let images = self.images_dir();
                if let Err(e) = std::fs::create_dir_all(&images) {
                    log::debug(&format!("clipboard image dir failed: {e}"));
                    return;
                }
                let name = image_file_name(id, self.loaded, self.boot_tag);
                if let Err(e) = std::fs::write(images.join(&name), &png) {
                    log::debug(&format!("clipboard image save failed: {e}"));
                    return;
                }
                ClipItem { image_file: Some(name), ..self.item(id, ClipKind::Image) }
            }
        };
        self.next_id += 1;
        let dropped = self.store.add(ClipItem { private, app, ..item });
        self.delete_files(dropped);
        self.prune_image_dir();
        if let Some(dev) = dev {
            self.load_thumb(id, dev);
        }
        if self.preview.is_none() {
            self.scroll = 0.0;
        }
        self.dirty = true;
        self.save(false);
    }

    fn load_thumb(&mut self, id: u64, dev: &RenderDevice) {
        if self.thumbs.contains_key(&id) {
            return;
        }
        let Some(item) = self.store.items.iter().find(|i| i.id == id) else { return };
        let bmp = match (&item.kind, &item.image_file, item.files.first()) {
            (ClipKind::Image, Some(f), _) => std::fs::read(self.images_dir().join(f))
                .ok()
                .and_then(|b| decode_bitmap(dev, &b, THUMB_PX).ok()),
            (ClipKind::Files, _, Some(path)) => exe_icon(dev, path).ok(),
            _ => None,
        };
        if let Some(b) = bmp {
            if self.thumbs.len() >= MAX_THUMBS {
                let keep: Vec<u64> = self.store.items.iter().take(MAX_THUMBS / 2).map(|i| i.id).collect();
                self.thumbs.retain(|k, _| keep.contains(k));
            }
            self.thumbs.insert(id, b);
        }
    }

    /// Opens a full-island preview for an image card (using the original
    /// full-resolution PNG) or a non-private text/link card. Returns true when
    /// handled.
    fn open_preview(&mut self, id: u64, dev: Option<&RenderDevice>, hwnd: HWND) -> bool {
        let Some(item) = self.store.items.iter().find(|i| i.id == id).cloned() else { return false };
        let now = Instant::now();
        if let Some(prev) = &mut self.preview {
            if prev.id == id {
                if prev.closing {
                    let cur = prev.progress(now);
                    prev.closing = false;
                    prev.anim_from = cur;
                    prev.anim_start = now;
                    if !hwnd.is_invalid() {
                        self.preview_keys.focus(hwnd);
                    }
                }
                return true;
            }
        }
        let content = match item.kind {
            ClipKind::Image => {
                let bitmap = item.image_file.as_ref().and_then(|f| {
                    let bytes = match std::fs::read(self.images_dir().join(f)) {
                        Ok(b) => b,
                        Err(e) => {
                            log::debug(&format!("clipboard preview image missing: {e}"));
                            return None;
                        }
                    };
                    let dev = dev?;
                    match decode_original_bitmap(dev, &bytes) {
                        Ok(bmp) => Some(bmp),
                        Err(e) => {
                            log::debug(&format!("clipboard preview decode failed: {e}"));
                            None
                        }
                    }
                });
                PreviewContent::Image { bitmap }
            }
            ClipKind::Text | ClipKind::Link if !item.private => PreviewContent::Text {
                text: item.text.unwrap_or_default(),
                scroll: 0.0,
                layout: None,
            },
            _ => return false,
        };
        // Keep `self.search.text` intact while handing keyboard focus to Escape handling.
        if self.search.active() {
            self.search.let_go();
        }
        if !hwnd.is_invalid() {
            self.preview_keys.focus(hwnd);
        }
        let anim_from = if crate::ui::hover::animations_on() { 0.0 } else { 1.0 };
        self.preview = Some(ExpandedPreview { id, content, closing: false, anim_start: now, anim_from });
        true
    }

    /// Starts the smooth closing transition (or closes immediately if animations are off).
    fn start_close_preview(&mut self) {
        let Some(prev) = &mut self.preview else { return };
        if !crate::ui::hover::animations_on() {
            self.finish_close_preview();
            return;
        }
        if prev.closing {
            return;
        }
        let now = Instant::now();
        let cur = prev.progress(now);
        prev.closing = true;
        prev.anim_from = cur;
        prev.anim_start = now;
        self.preview_keys.release();
    }

    /// Completes closing the preview and immediately frees GPU/DirectWrite resources.
    fn finish_close_preview(&mut self) {
        self.preview = None;
        self.preview_keys.release();
    }

    fn draw_preview(&mut self, p: &mut Painter, full: RectF, hits: &mut Vec<HitRegion>) {
        let now = Instant::now();
        let Some(prev) = &mut self.preview else { return };
        let t = prev.progress(now);
        let animating = t < 0.999;
        let theme = p.theme.clone();
        let prev_tf = if animating {
            let scale = 0.95 + 0.05 * t;
            let tf = p.push_scale(full.x + full.w * 0.5, full.y + full.h * 0.5, scale);
            p.push_layer_opacity(full, t);
            Some(tf)
        } else {
            None
        };

        let outer = full.inset(12.0);
        p.round_rect(outer, CARD_R, faint(theme.text, 0x0E));
        match &mut prev.content {
            PreviewContent::Image { bitmap } => {
                let slot = outer.inset(6.0);
                match bitmap {
                    Some(bmp) => {
                        let px = unsafe { bmp.GetPixelSize() };
                        let dest = fitted_image((px.width, px.height), slot, p.scale());
                        p.image_cubic(bmp, dest, 8.0);
                    }
                    None => {
                        let mid = slot.y + slot.h / 2.0;
                        p.icon(GLYPH_IMAGE, RectF { y: mid - 30.0, h: 26.0, ..slot }, 22.0, theme.subtext);
                        let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
                        p.text(tr("Image unavailable"), RectF { y: mid + 4.0, h: 18.0, ..slot }, &st);
                    }
                }
            }
            PreviewContent::Text { text, scroll, layout } => {
                let view = RectF { x: outer.x + 14.0, y: outer.y + 12.0, w: (outer.w - 30.0).max(1.0), h: (outer.h - 24.0).max(1.0) };
                let width_key = (view.w * 10.0).round() as u32;
                let st = TextStyle { size: 13.0, weight: 400, color: theme.text, ellipsis: false, ..TextStyle::default() };
                if layout.as_ref().is_none_or(|(k, _, _)| *k != width_key) {
                    *layout = p.lines(text, view.w, &st).map(|ly| {
                        let h = Painter::lines_height(&ly);
                        (width_key, ly, h)
                    });
                }
                if let Some((_, ly, content_h)) = layout {
                    let total_h = *content_h + 4.0;
                    *scroll = (*scroll).clamp(0.0, (total_h - view.h).max(0.0));
                    if !prev.closing {
                        let scroll_view = RectF { w: view.w + 10.0, ..view };
                        crate::ui::scroll::report(scroll_view, *scroll, total_h, false, TEXT_PREVIEW_WHEEL_STEP);
                    }
                    p.push_clip(view);
                    p.draw_lines(ly, view.x, view.y - *scroll, theme.text);
                    p.pop_clip();
                }
            }
        }

        if let Some(tf) = prev_tf {
            p.pop_layer();
            p.pop_transform(tf);
        }
        hits.push(HitRegion { rect: full, action: Action::Clip(ClipAction::ClosePreview), drag: false });
    }

    /// Puts an item back on the clipboard; true when it worked.
    /// When `bump` is true, moves the item to the front of history.
    fn copy_back(&mut self, id: u64, hwnd: HWND, bump: bool) -> bool {
        let Some(item) = self.store.items.iter().find(|i| i.id == id).cloned() else { return false };
        let res = match item.kind {
            ClipKind::Text | ClipKind::Link => watch::write(hwnd, Payload::Text(item.text.as_deref().unwrap_or(""))),
            ClipKind::Files => watch::write(hwnd, Payload::Files(&item.files)),
            ClipKind::Image => {
                let Some(f) = &item.image_file else { return false };
                match std::fs::read(self.images_dir().join(f)) {
                    Ok(png) => match imaging::png_to_dib(&png) {
                        Ok(dib) => watch::write(hwnd, Payload::Image { png: &png, dib: &dib }),
                        Err(e) => Err(e),
                    },
                    Err(e) => {
                        log::debug(&format!("clipboard image missing: {e}"));
                        return false;
                    }
                }
            }
        };
        if let Err(e) = res {
            log::debug(&format!("copy back failed: {e}"));
            return false;
        }
        if bump {
            if let Some(pos) = self.store.items.iter().position(|i| i.id == id) {
                let mut it = self.store.items.remove(pos);
                it.at_ms = now_unix_ms();
                self.store.items.insert(0, it);
                self.dirty = true;
                self.save(false);
            }
        }
        true
    }

    fn drag_out(&mut self, id: u64) {
        let Some(item) = self.store.items.iter().find(|i| i.id == id).cloned() else { return };
        let images = self.images_dir();
        let image_path: Vec<String> =
            item.image_file.iter().map(|f| images.join(f).to_string_lossy().into_owned()).collect();
        let res = match item.kind {
            ClipKind::Text | ClipKind::Link => dragout::drag(DragPayload::Text(item.text.as_deref().unwrap_or("")), DROPEFFECT_COPY),
            ClipKind::Files => dragout::drag(DragPayload::Files(&item.files), DROPEFFECT_COPY),
            ClipKind::Image => dragout::drag(DragPayload::Files(&image_path), DROPEFFECT_COPY),
        };
        if let Err(e) = res {
            log::debug(&format!("drag out failed: {e}"));
        }
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mut x = r.x;
        for (label, kind) in TABS {
            let label = tr(label);
            let on = self.tab == kind;
            let st = TextStyle {
                size: 11.5,
                weight: 600,
                color: if on { theme.text } else { theme.subtext },
                align: Align::Center,
                ..TextStyle::default()
            };
            let w = 12.0 + p.text_width(label, &st).ceil();
            let pill = RectF { x, y: r.y, w, h: r.h };
            if on {
                p.round_rect(pill, r.h / 2.0, faint(theme.text, 0x1F));
            }
            p.text(label, pill, &st);
            hits.push(HitRegion { rect: pill, action: Action::Clip(ClipAction::Tab(kind)), drag: false });
            x += w + 2.0;
        }
        // Right side: pause, clear, search.
        let right = r.x + r.w;
        let armed = clear_confirmed(self.clear_armed, tick_ms());
        let clear = if armed {
            let st = TextStyle { size: 11.0, weight: 600, color: DANGER, align: Align::Center, ..TextStyle::default() };
            let words = tr("Clear unpinned?");
            let w = (p.text_width(words, &st).ceil() + 20.0).max(104.0);
            let c = RectF { x: right - w, y: r.y, w, h: r.h };
            p.round_rect(c, r.h / 2.0, faint(DANGER, 0x33));
            p.text(words, c, &st);
            c
        } else {
            let c = RectF { x: right - 24.0, y: r.y, w: 24.0, h: r.h };
            p.icon(GLYPH_DELETE, c, 12.0, theme.subtext);
            c
        };
        hits.push(HitRegion { rect: clear, action: Action::Clip(ClipAction::ClearUnpinned), drag: false });
        let pause = RectF { x: clear.x - 26.0, w: 24.0, ..clear };
        let (g, c) = if self.paused { (GLYPH_RECORD, theme.accent) } else { (GLYPH_PAUSE, theme.subtext) };
        p.icon(g, pause, 12.0, c);
        hits.push(HitRegion { rect: pause, action: Action::Clip(ClipAction::TogglePause), drag: false });
        let search = RectF { x: pause.x - 6.0 - SEARCH_W, y: r.y, w: SEARCH_W, h: r.h };
        p.round_rect(search, r.h / 2.0, faint(theme.text, if self.search.active() { 0x24 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: search.x + 6.0, w: 18.0, ..search }, 11.0, theme.subtext);
        let field = RectF { x: search.x + 26.0, w: search.w - 32.0, ..search };
        self.search.draw(p, field, tr("Search"), 12.0);
        hits.push(HitRegion { rect: search, action: Action::Clip(ClipAction::FocusSearch), drag: false });
        if self.paused {
            let note = RectF { x: x + 6.0, w: search.x - x - 12.0, ..r };
            p.text(tr("Paused"), note, &TextStyle { size: 11.0, weight: 600, color: theme.accent, ..TextStyle::default() });
        }
    }

    fn draw_card(&self, p: &mut Painter, r: RectF, it: &ClipItem, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, CARD_R, faint(theme.text, 0x12));
        let body = RectF { x: r.x + 10.0, y: r.y + 10.0, w: r.w - 20.0, h: r.h - FOOT_H - 12.0 };
        hits.push(HitRegion { rect: RectF { h: r.h - FOOT_H, ..r }, action: Action::Clip(ClipAction::Copy(it.id)), drag: false });
        match it.kind {
            ClipKind::Image => {
                let slot = RectF { x: r.x + 4.0, y: r.y + 4.0, w: r.w - 8.0, h: r.h - FOOT_H - 6.0 };
                match self.thumbs.get(&it.id) {
                    Some(b) => {
                        let px = unsafe { b.GetPixelSize() };
                        let dest = fitted_image((px.width, px.height), slot, p.scale());
                        p.image_cubic(b, dest, CARD_R - 4.0);
                    }
                    None => p.icon(GLYPH_IMAGE, body, 22.0, theme.subtext),
                }
            }
            ClipKind::Text | ClipKind::Link if it.private => {
                p.icon(GLYPH_LOCK, RectF { w: 20.0, h: 20.0, ..body }, 14.0, theme.accent);
                let dots = TextStyle { size: 16.0, weight: 700, color: theme.text, ..TextStyle::default() };
                p.text(&"\u{2022}".repeat(8), RectF { y: body.y + 28.0, h: 22.0, ..body }, &dots);
                let st = TextStyle { size: 11.0, color: theme.subtext, ellipsis: false, ..TextStyle::default() };
                p.text(tr("Hidden (password). Click to copy it again."), RectF { y: body.y + 54.0, h: body.h - 54.0, ..body }, &st);
            }
            ClipKind::Text => {
                let st = TextStyle { size: 12.0, color: theme.text, ellipsis: false, ..TextStyle::default() };
                let t: String = it.text.as_deref().unwrap_or("").chars().take(400).collect();
                p.text(t.trim(), body, &st);
            }
            ClipKind::Link => {
                let url = it.text.as_deref().unwrap_or("").trim();
                p.icon(GLYPH_LINK, RectF { w: 20.0, h: 20.0, ..body }, 14.0, theme.accent);
                let host = TextStyle { size: 13.0, weight: 700, color: theme.text, ..TextStyle::default() };
                p.text(link_host(url), RectF { y: body.y + 24.0, h: 20.0, ..body }, &host);
                let st = TextStyle { size: 11.0, color: theme.accent, ellipsis: false, ..TextStyle::default() };
                p.text(url, RectF { y: body.y + 46.0, h: body.h - 46.0, ..body }, &st);
            }
            ClipKind::Files => {
                let icon = RectF { x: body.x, y: body.y, w: 32.0, h: 32.0 };
                match self.thumbs.get(&it.id) {
                    Some(b) => p.image(b, icon, 0.0),
                    None => p.icon(GLYPH_FILES, icon, 22.0, theme.accent),
                }
                let first = it.files.first().map_or("", |f| file_name(f));
                let name = TextStyle { size: 12.0, weight: 600, color: theme.text, ellipsis: false, ..TextStyle::default() };
                p.text(first, RectF { y: body.y + 38.0, h: 34.0, ..body }, &name);
                if it.files.len() > 1 {
                    let more = trf("+{} more", &[&(it.files.len() - 1)]);
                    let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
                    p.text(&more, RectF { y: body.y + 74.0, h: 16.0, ..body }, &st);
                }
            }
        }
        // Footer: kind + age, pin and delete.
        let foot = RectF { x: r.x + 10.0, y: r.y + r.h - FOOT_H, w: r.w - 14.0, h: FOOT_H - 4.0 };
        let glyph = match it.kind {
            ClipKind::Text => GLYPH_TEXT,
            ClipKind::Link => GLYPH_LINK,
            ClipKind::Image => GLYPH_IMAGE,
            ClipKind::Files => GLYPH_FILES,
        };
        p.icon(glyph, RectF { w: 14.0, ..foot }, 10.0, theme.subtext);
        let age = TextStyle { size: 10.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(&relative_time(now, it.at_ms), RectF { x: foot.x + 18.0, w: 40.0, ..foot }, &age);
        let del = RectF { x: foot.x + foot.w - 22.0, w: 22.0, ..foot };
        p.icon(GLYPH_DELETE, del, 11.0, theme.subtext);
        hits.push(HitRegion { rect: del, action: Action::Clip(ClipAction::Delete(it.id)), drag: false });
        let pin = RectF { x: del.x - 24.0, ..del };
        let (g, c) = if it.pinned { (GLYPH_PINNED, theme.accent) } else { (GLYPH_PIN, theme.subtext) };
        p.icon(g, pin, 11.0, c);
        hits.push(HitRegion { rect: pin, action: Action::Clip(ClipAction::Pin(it.id, !it.pinned)), drag: false });
        if it.app.is_some() {
            let skip = RectF { x: pin.x - 24.0, ..pin };
            p.icon(GLYPH_SKIP_APP, skip, 11.0, theme.subtext);
            hits.push(HitRegion { rect: skip, action: Action::Clip(ClipAction::SkipApp(it.id)), drag: false });
        }
    }

    fn draw_empty(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let mid = r.y + r.h / 2.0;
        p.icon(GLYPH_EMPTY, RectF { y: mid - 46.0, h: 30.0, ..r }, 22.0, theme.subtext);
        let (title, sub) = if self.search.text.is_empty() {
            (tr("Nothing copied yet"), tr("Copy text, links, pictures or files and they show up here"))
        } else {
            (tr("No matches"), tr("Try another word, or another tab"))
        };
        let t = TextStyle { size: 14.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(title, RectF { y: mid - 10.0, h: 20.0, ..r }, &t);
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.text(sub, RectF { y: mid + 12.0, h: 18.0, ..r }, &s);
    }
}

impl Panel for ClipPanel {
    fn id(&self) -> PanelId {
        PanelId::Clipboard
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.open = true;
        let ids: Vec<u64> = self.store.items.iter().take(MAX_THUMBS).map(|i| i.id).collect();
        for id in ids {
            self.load_thumb(id, ctx.dev);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.open = false;
        self.finish_close_preview();
        self.search.release();
        self.clear_armed = None;
        self.save(true);
    }

    fn full_island(&self) -> bool {
        let now = Instant::now();
        self.preview.as_ref().is_some_and(|p| !(p.closing && p.anim_done(now)))
    }

    fn tick_ms(&self) -> Option<u32> {
        let now = Instant::now();
        self.preview.as_ref().filter(|p| p.closing || !p.anim_done(now)).map(|_| 8)
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        if self.preview.as_ref().is_some_and(|prev| prev.closing && prev.anim_done(Instant::now())) {
            self.finish_close_preview();
        }
        if self.preview.is_some() {
            self.draw_preview(p, area, hits);
            return;
        }
        let head = RectF { h: HEAD_H, ..area };
        self.draw_head(p, head, hits);
        let strip = RectF { y: area.y + HEAD_H + 10.0, h: area.h - HEAD_H - 12.0, ..area };
        let shown: Vec<ClipItem> = self.store.search(&self.search.text, self.tab).into_iter().cloned().collect();
        if shown.is_empty() {
            self.draw_empty(p, strip);
            return;
        }
        let content = strip_content_width(shown.len(), CARD_W, CARD_GAP, strip.w, TRAILING_PAD);
        self.scroll = clamp_scroll_padded(self.scroll, shown.len(), CARD_W, CARD_GAP, strip.w, TRAILING_PAD);
        // Report an outer bottom gutter so the horizontal overlay scrollbar sits
        // cleanly beneath card footers rather than overlapping footer icons.
        let scroll_view = RectF { h: strip.h + SCROLL_GUTTER, ..strip };
        crate::ui::scroll::report(scroll_view, self.scroll, content, true, WHEEL_STEP);
        let now = now_unix_ms();
        // 1 DIP vertical bleed keeps rounded top/bottom card corners crisp.
        p.push_clip(RectF { x: strip.x, y: strip.y - 1.0, w: strip.w, h: strip.h + 2.0 });
        for (i, it) in shown.iter().enumerate() {
            let x = strip.x + i as f32 * (CARD_W + CARD_GAP) - self.scroll;
            if x + CARD_W < strip.x || x > strip.x + strip.w {
                continue;
            }
            self.draw_card(p, RectF { x, w: CARD_W, ..strip }, it, now, hits);
        }
        p.pop_clip();
        // Cards cut off at the edges must not take clicks outside the strip.
        hits.retain(|h| !matches!(h.action, Action::Clip(_)) || h.rect.y < strip.y || overlaps(h.rect, strip));
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Clip(a) = a else { return false };
        match a {
            ClipAction::Tab(k) => {
                self.tab = *k;
                self.scroll = 0.0;
            }
            ClipAction::FocusSearch => self.search.focus(ctx.hwnd),
            ClipAction::Copy(id) => {
                self.search.release();
                if self.copy_back(*id, ctx.hwnd, true) {
                    let (fg, class) = watch::foreground();
                    if watch::should_paste(ctx.cfg.clipboard.paste_on_click, class.as_deref(), fg == ctx.hwnd) {
                        watch::send_paste();
                    }
                }
            }
            ClipAction::ClosePreview => return false,
            ClipAction::SkipApp(id) => {
                let Some(app) = self.store.items.iter().find(|i| i.id == *id).and_then(|i| i.app.clone()) else { return true };
                let mut skip = ctx.cfg.clipboard.skip_apps.clone();
                if !skip.contains(&app) {
                    skip.push(app.clone());
                }
                if let Err(e) = crate::settings::edit::save_key("clipboard", "skip_apps", &crate::settings::edit::toml_array(&skip)) {
                    log::debug(&format!("clipboard: {e}"));
                }
                // Its copies that aren't pinned go too.
                if !self.loaded && !self.skipped_apps_before_load.iter().any(|a| a.eq_ignore_ascii_case(&app)) {
                    self.skipped_apps_before_load.push(app.clone());
                }
                let gone: Vec<u64> = self.store.items.iter().filter(|i| !i.pinned && i.app.as_deref() == Some(&app)).map(|i| i.id).collect();
                for id in gone {
                    let f = self.store.remove(id);
                    self.delete_files(f.into_iter().collect());
                    self.thumbs.remove(&id);
                    if self.preview.as_ref().is_some_and(|p| p.id == id) {
                        self.finish_close_preview();
                    }
                }
                self.dirty = true;
                self.save(false);
            }
            ClipAction::Pin(id, on) => {
                self.store.pin(*id, *on);
                self.dirty = true;
                self.save(false);
            }
            ClipAction::Delete(id) => {
                let f = self.store.remove(*id);
                self.delete_files(f.into_iter().collect());
                self.thumbs.remove(id);
                if self.preview.as_ref().is_some_and(|p| p.id == *id) {
                    self.finish_close_preview();
                }
                self.dirty = true;
                self.save(false);
            }
            ClipAction::ClearUnpinned => {
                if !clear_confirmed(self.clear_armed, tick_ms()) {
                    self.clear_armed = Some(tick_ms());
                    return true;
                }
                self.clear_armed = None;
                if !self.loaded {
                    self.cleared_unpinned_before_load = true;
                }
                let files = self.store.clear_unpinned();
                self.delete_files(files);
                self.thumbs.retain(|id, _| self.store.items.iter().any(|i| i.id == *id));
                if self.preview.as_ref().is_some_and(|p| !self.store.items.iter().any(|i| i.id == p.id)) {
                    self.finish_close_preview();
                }
                self.dirty = true;
                self.save(true);
            }
            ClipAction::TogglePause => self.paused = !self.paused,
            ClipAction::DragStart(id) => self.drag_out(*id),
        }
        true
    }

    fn on_right_click(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Clip(ClipAction::Copy(id)) => self.open_preview(*id, Some(ctx.dev), ctx.hwnd),
            Action::Clip(ClipAction::ClosePreview) if self.preview.is_some() => {
                self.start_close_preview();
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::ClipboardLoaded(items) => {
                self.merge_loaded(items.clone(), ctx.cfg.clipboard.max_items, Some(ctx.dev));
                true
            }
            AppEvent::ClipboardChanged if ctx.cfg.clipboard.enabled => {
                if self.max_items != ctx.cfg.clipboard.max_items {
                    self.max_items = ctx.cfg.clipboard.max_items;
                    let dropped = self.store.set_max(self.max_items);
                    self.delete_files(dropped);
                }
                match watch::read(ctx.hwnd, self.paused, ctx.cfg.clipboard.capture_private, &ctx.cfg.clipboard.skip_apps) {
                    Some((c, private, app)) => {
                        self.capture(c, private, app, Some(ctx.dev));
                        true
                    }
                    None => {
                        self.save(false);
                        false
                    }
                }
            }
            _ => false,
        }
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        if key == VK_ESCAPE && self.preview.is_some() {
            self.start_close_preview();
            return true;
        }
        false
    }

    fn on_char(&mut self, c: char, _ctx: &mut Ctx) -> bool {
        if self.preview.is_some() {
            if c == '\u{1b}' {
                self.start_close_preview();
                return true;
            }
            return false;
        }
        if !self.search.active() {
            return false;
        }
        if c == '\u{1b}' && self.search.text.is_empty() {
            self.search.release();
            return true;
        }
        self.search.type_char(c);
        self.scroll = 0.0;
        true
    }

    fn smooth_wheel(&self) -> bool {
        match &self.preview {
            None => true,
            Some(p) if !p.closing && matches!(p.content, PreviewContent::Text { .. }) => true,
            Some(_) => false,
        }
    }

    fn set_scroll(&mut self, v: f32) {
        match &mut self.preview {
            None => self.scroll = v,
            Some(ExpandedPreview { content: PreviewContent::Text { scroll, .. }, closing: false, .. }) => *scroll = v,
            Some(_) => {}
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        match &mut self.preview {
            None => {
                self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
                true
            }
            Some(ExpandedPreview { content: PreviewContent::Text { scroll, .. }, closing: false, .. }) => {
                *scroll -= delta as f32 / 120.0 * TEXT_PREVIEW_WHEEL_STEP;
                true
            }
            Some(_) => false,
        }
    }
}

impl Drop for ClipPanel {
    fn drop(&mut self) {
        self.save(true);
    }
}

fn overlaps(a: RectF, b: RectF) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times_read_naturally() {
        let now = 10_000_000;
        assert_eq!(relative_time(now, now - 5_000), "now");
        assert_eq!(relative_time(now, now - 3 * 60_000), "3m");
        assert_eq!(relative_time(now, now - 5 * 3_600_000), "5h");
        assert_eq!(relative_time(now + 3 * 86_400_000, now), "3d");
        assert_eq!(relative_time(now, now + 1_000), "now", "clock skew");
    }

    #[test]
    fn scroll_stays_within_the_strip() {
        // 5 cards of 100 + 10 gap = 540 wide content; 300 view.
        assert_eq!(clamp_scroll(-50.0, 5, 100.0, 10.0, 300.0), 0.0);
        assert_eq!(clamp_scroll(1000.0, 5, 100.0, 10.0, 300.0), 240.0);
        assert_eq!(clamp_scroll(100.0, 5, 100.0, 10.0, 300.0), 100.0);
        assert_eq!(clamp_scroll(100.0, 2, 100.0, 10.0, 300.0), 0.0, "fits: no scroll");
    }

    #[test]
    fn clear_needs_a_second_click_soon_after_the_first() {
        assert!(!clear_confirmed(None, 5_000));
        assert!(clear_confirmed(Some(5_000), 6_000));
        assert!(!clear_confirmed(Some(5_000), 5_000 + CLEAR_CONFIRM_MS + 1));
    }

    #[test]
    fn link_host_strips_scheme_path_and_www() {
        assert_eq!(link_host("https://www.example.com/a/b?c"), "example.com");
        assert_eq!(link_host("http://x.y:8080"), "x.y:8080");
        assert_eq!(link_host("https://sub.site.io"), "sub.site.io");
    }

    fn temp_clip_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pp-clip-panel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("images")).unwrap();
        d
    }

    fn sample_bmp() -> Vec<u8> {
        // As `watch` hands a copied picture on: with a file's header, which
        // the decoder needs.
        watch::bmp_from_dib(&watch::dib_from_bgra(1, 1, &[0x10, 0x20, 0x30, 0xFF])).unwrap()
    }

    #[test]
    fn early_image_filename_is_boot_scoped_and_never_collides_with_saved_ids() {
        let early = image_file_name(1, false, 42);
        let normal = image_file_name(1, true, 42);
        assert_eq!(early, "boot-42-1.png");
        assert_eq!(normal, "1.png");
        assert_ne!(early, normal);
    }

    #[test]
    fn rekey_map_handles_overlapping_id_reassignments_without_clobber() {
        let mut m = HashMap::from([(1u64, "first"), (2u64, "second"), (9u64, "untouched")]);
        rekey_map(&mut m, &[(1, 2), (2, 3)]);
        assert_eq!(m.get(&1), None);
        assert_eq!(m.get(&2), Some(&"first"));
        assert_eq!(m.get(&3), Some(&"second"));
        assert_eq!(m.get(&9), Some(&"untouched"));
    }

    #[test]
    fn early_text_and_image_captures_merge_without_colliding_or_clobbering_disk() {
        let _ui = crate::ui_thread();
        let d = temp_clip_dir("early-capture");
        let existing_png = b"existing-saved-image-bytes";
        std::fs::write(d.join("images").join("1.png"), existing_png).unwrap();
        let mut disk = ClipStore::new(10);
        disk.add(ClipItem {
            id: 1,
            kind: ClipKind::Image,
            text: None,
            files: vec![],
            image_file: Some("1.png".into()),
            pinned: false,
            at_ms: 100,
            private: false,
            app: None,
        });
        disk.save(&d.join("history.json")).unwrap();

        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.capture(Captured::Image(sample_bmp()), false, Some("paint.exe".into()), None);
        panel.capture(Captured::Text("early text".into()), false, Some("notepad.exe".into()), None);

        // Saved history.json and images/1.png must be untouched before merge.
        assert_eq!(std::fs::read(d.join("images").join("1.png")).unwrap(), existing_png);
        assert_eq!(ClipStore::load(&d.join("history.json"), 10).items.len(), 1);
        let early_img = panel.store.items.iter().find(|i| i.kind == ClipKind::Image).unwrap();
        let early_name = early_img.image_file.clone().unwrap();
        assert!(early_name.starts_with(&panel.boot_prefix()));
        assert!(d.join("images").join(&early_name).exists());

        // Merge loaded history with configured max_items.
        let loaded = ClipStore::load(&d.join("history.json"), 10).items;
        panel.merge_loaded(loaded, 10, None);

        assert!(panel.loaded);
        assert_eq!(panel.store.items.len(), 3);
        assert_eq!(panel.store.items[0].text.as_deref(), Some("early text"));
        assert_eq!(panel.store.items[1].image_file.as_deref(), Some(early_name.as_str()));
        assert_eq!(panel.store.items[2].image_file.as_deref(), Some("1.png"));
        assert_eq!(std::fs::read(d.join("images").join("1.png")).unwrap(), existing_png);
        // Merged state was persisted atomically to history.json.
        assert_eq!(ClipStore::load(&d.join("history.json"), 10).items.len(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn preload_pin_delete_and_skip_app_preserve_intent_across_merge() {
        let d = temp_clip_dir("preload-actions");
        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.capture(Captured::Text("keep-pinned".into()), false, Some("a.exe".into()), None);
        panel.capture(Captured::Text("delete-me".into()), false, Some("a.exe".into()), None);
        let keep_id = panel.store.items.iter().find(|i| i.text.as_deref() == Some("keep-pinned")).unwrap().id;
        let del_id = panel.store.items.iter().find(|i| i.text.as_deref() == Some("delete-me")).unwrap().id;
        panel.store.pin(keep_id, true);
        panel.store.remove(del_id);
        panel.skipped_apps_before_load.push("noisy.exe".into());
        panel.dirty = true;

        let loaded = vec![
            ClipItem { id: 5, kind: ClipKind::Text, text: Some("from-noisy".into()), files: vec![], image_file: None, pinned: false, at_ms: 50, private: false, app: Some("noisy.exe".into()) },
            ClipItem { id: 4, kind: ClipKind::Text, text: Some("from-quiet".into()), files: vec![], image_file: None, pinned: false, at_ms: 40, private: false, app: Some("quiet.exe".into()) },
        ];
        panel.merge_loaded(loaded, 10, None);

        let texts: Vec<&str> = panel.store.items.iter().filter_map(|i| i.text.as_deref()).collect();
        assert_eq!(texts, ["keep-pinned", "from-quiet"]);
        assert!(panel.store.items[0].pinned);
        assert_eq!(panel.next_id, 7);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn early_shutdown_before_load_never_overwrites_history_or_deletes_saved_images() {
        let d = temp_clip_dir("early-shutdown");
        let saved_img = d.join("images").join("1.png");
        std::fs::write(&saved_img, b"saved-png").unwrap();
        let mut disk = ClipStore::new(10);
        disk.add(ClipItem {
            id: 1,
            kind: ClipKind::Image,
            text: None,
            files: vec![],
            image_file: Some("1.png".into()),
            pinned: false,
            at_ms: 100,
            private: false,
            app: None,
        });
        disk.save(&d.join("history.json")).unwrap();

        {
            let mut panel = ClipPanel::pending_in(d.clone(), 10);
            panel.capture(Captured::Text("transient-before-load".into()), false, None, None);
            // Attempting to delete a saved image filename while unloaded is blocked.
            panel.delete_files(vec!["1.png".into()]);
            // Drop runs while panel.loaded == false.
        }

        let after = ClipStore::load(&d.join("history.json"), 10);
        assert_eq!(after.items.len(), 1);
        assert_eq!(after.items[0].image_file.as_deref(), Some("1.png"));
        assert!(saved_img.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fitted_image_preserves_aspect_centers_and_never_upscales_small_images() {
        let slot = RectF { x: 4.0, y: 4.0, w: 124.0, h: 134.0 };
        // 16:9 screenshot (512x288): fills slot width, centered vertically, exact aspect.
        for scale in [1.0, 1.5, 2.0] {
            let r = fitted_image((512, 288), slot, scale);
            assert!((r.w - 124.0).abs() < 0.01, "scale={scale}: {r:?}");
            assert!((r.h - 69.75).abs() < 0.05, "scale={scale}: {r:?}");
            assert!((r.x - slot.x).abs() < 0.01);
            assert!(((r.y - slot.y) - (slot.y + slot.h - (r.y + r.h))).abs() < 0.01);
        }
        // Ultrawide 21:9 (512x214): fills width, centered vertically, never cropped.
        let wide = fitted_image((512, 214), slot, 1.5);
        assert!((wide.w - 124.0).abs() < 0.01);
        assert!((wide.h / wide.w - 214.0 / 512.0).abs() < 0.002);
        // Portrait screenshot (288x512): fills height, centered horizontally.
        let tall = fitted_image((288, 512), slot, 1.5);
        assert!((tall.h - 134.0).abs() < 0.01);
        assert!((tall.w / tall.h - 288.0 / 512.0).abs() < 0.002);
        assert!(((tall.x - slot.x) - (slot.x + slot.w - (tall.x + tall.w))).abs() < 0.01);
        // Small image (64x48): never upscaled beyond 1:1 physical pixels.
        let small_1x = fitted_image((64, 48), slot, 1.0);
        assert!((small_1x.w - 64.0).abs() < 0.01 && (small_1x.h - 48.0).abs() < 0.01);
        let small_2x = fitted_image((64, 48), slot, 2.0);
        assert!((small_2x.w - 32.0).abs() < 0.01 && (small_2x.h - 24.0).abs() < 0.01);
        assert!(((small_2x.x - slot.x) - (slot.x + slot.w - (small_2x.x + small_2x.w))).abs() < 0.01);
    }

    #[test]
    fn captured_screenshot_keeps_full_resolution_png_while_thumb_decodes_within_limit() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let d = temp_clip_dir("fullres-png");
        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.loaded = true;
        // 800x450 (16:9) raw DIB screenshot -> saved on disk as lossless PNG.
        let px = vec![0x80u8; 800 * 450 * 4];
        let bmp = watch::bmp_from_dib(&watch::dib_from_bgra(800, 450, &px)).unwrap();
        panel.capture(Captured::Image(bmp), false, None, None);

        let fname = panel.store.items[0].image_file.as_ref().unwrap();
        let saved_png = std::fs::read(d.join("images").join(fname)).unwrap();
        assert!(imaging::is_png(&saved_png));
        // Full original resolution is untouched on disk.
        let (orig_w, orig_h, _) = crate::render::image::decode_pixels(&saved_png, u32::MAX).unwrap();
        assert_eq!((orig_w, orig_h), (800, 450));
        // Thumbnail decodes to exact 16:9 within THUMB_PX (512).
        let (tw, th, _) = crate::render::image::decode_pixels(&saved_png, THUMB_PX).unwrap();
        assert_eq!((tw, th), (512, 288));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn trailing_scroll_padding_reveals_final_card_and_scrollbar_sits_below_footers() {
        let strip = RectF { x: 16.0, y: 82.0, w: 528.0, h: 160.0 };
        // Fitting strip (3 cards = 416 DIP <= 528 DIP): no trailing scroll or scrollbar.
        let fit_content = strip_content_width(3, CARD_W, CARD_GAP, strip.w, TRAILING_PAD);
        assert_eq!(fit_content, 416.0);
        assert_eq!(clamp_scroll_padded(500.0, 3, CARD_W, CARD_GAP, strip.w, TRAILING_PAD), 0.0);

        // Overflowing strip (5 cards = 700 DIP > 528 DIP): adds TRAILING_PAD so
        // the final card's right edge stops TRAILING_PAD inside the right clip edge.
        let over_content = strip_content_width(5, CARD_W, CARD_GAP, strip.w, TRAILING_PAD);
        assert_eq!(over_content, 700.0 + TRAILING_PAD);
        let max_scroll = clamp_scroll_padded(10_000.0, 5, CARD_W, CARD_GAP, strip.w, TRAILING_PAD);
        let last_right = strip.x + 4.0 * (CARD_W + CARD_GAP) + CARD_W - max_scroll;
        assert!((last_right - (strip.x + strip.w - TRAILING_PAD)).abs() < 0.01);

        // Outer bottom gutter places the horizontal thumb cleanly below card footers.
        let scroll_view = RectF { h: strip.h + SCROLL_GUTTER, ..strip };
        crate::ui::scroll::report(scroll_view, max_scroll, over_content, true, WHEEL_STEP);
        let info = crate::ui::scroll::take().unwrap();
        let thumb = info.thumb().unwrap();
        assert!(thumb.y >= strip.y + strip.h + 3.0, "thumb must sit below card bottom: {thumb:?}");
        // Footer buttons end at strip.y + strip.h - 4.0; scrollbar grab must not reach them.
        assert!(!info.grabs(thumb.x + 10.0, strip.y + strip.h - 8.0));
    }

    #[test]
    fn preview_open_and_close_restores_tab_search_and_scroll_and_handles_missing_files() {
        let d = temp_clip_dir("preview-lifecycle");
        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.loaded = true;
        panel.store.add(ClipItem {
            id: 1,
            kind: ClipKind::Image,
            text: None,
            files: vec![],
            image_file: Some("missing.png".into()),
            pinned: false,
            at_ms: 100,
            private: false,
            app: None,
        });
        panel.tab = Some(ClipKind::Image);
        panel.search.text = "keep-query".into();
        panel.scroll = 148.0;

        // Missing image opens gracefully with bitmap == None, taking full_island and pausing wheel scroll.
        assert!(panel.open_preview(1, None, HWND::default()));
        assert!(panel.full_island());
        assert!(panel.preview.as_ref().is_some_and(|p| p.id == 1 && matches!(p.content, PreviewContent::Image { bitmap: None })));
        assert!(!panel.smooth_wheel());
        assert!(!panel.on_wheel(120));
        assert_eq!(panel.scroll, 148.0);

        // Finishing close releases preview and restores exact tab, search query, and scroll.
        panel.finish_close_preview();
        assert!(!panel.full_island());
        assert!(panel.preview.is_none());
        assert!(panel.smooth_wheel());
        assert_eq!(panel.tab, Some(ClipKind::Image));
        assert_eq!(panel.search.text, "keep-query");
        assert_eq!(panel.scroll, 148.0);

        // Corrupted image bytes also degrade gracefully without panicking.
        std::fs::write(d.join("images").join("bad.png"), b"not-a-valid-png").unwrap();
        panel.store.add(ClipItem {
            id: 2,
            kind: ClipKind::Image,
            text: None,
            files: vec![],
            image_file: Some("bad.png".into()),
            pinned: false,
            at_ms: 200,
            private: false,
            app: None,
        });
        assert!(panel.open_preview(2, None, HWND::default()));
        assert!(panel.preview.as_ref().is_some_and(|p| p.id == 2 && matches!(p.content, PreviewContent::Image { bitmap: None })));
        panel.finish_close_preview();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn text_preview_scrolls_long_text_preserves_line_breaks_and_skips_private_passwords() {
        use crate::ui::painter::shot;
        let d = temp_clip_dir("text-preview");
        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.loaded = true;
        let long_text = (1..=40).map(|i| format!("Line {i}: preserved paragraph break")).collect::<Vec<_>>().join("\n");
        panel.store.items = vec![
            ClipItem { id: 10, kind: ClipKind::Text, text: Some(long_text.clone()), files: vec![], image_file: None, pinned: false, at_ms: 200, private: false, app: None },
            ClipItem { id: 11, kind: ClipKind::Text, text: Some("secret-password".into()), files: vec![], image_file: None, pinned: false, at_ms: 100, private: true, app: None },
            ClipItem { id: 12, kind: ClipKind::Files, text: None, files: vec!["C:\\a.txt".into()], image_file: None, pinned: false, at_ms: 50, private: false, app: None },
        ];
        panel.tab = Some(ClipKind::Text);
        panel.search.text = "Line".into();
        panel.scroll = 88.0;

        // Private password and Files cards do not open a text preview.
        assert!(!panel.open_preview(11, None, HWND::default()));
        assert!(!panel.open_preview(12, None, HWND::default()));
        assert!(!panel.full_island());

        // Non-private text opens full-island text preview with vertical scroll independent of strip scroll.
        assert!(panel.open_preview(10, None, HWND::default()));
        assert!(panel.full_island());
        assert!(panel.smooth_wheel());
        let full = RectF { x: 0.0, y: 0.0, w: 560.0, h: 260.0 };
        let mut hits = Vec::new();
        let _ = crate::ui::scroll::take();
        let dev = shot::device();
        shot::drawn(&dev, (560, 260), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            panel.draw(p, full, &mut hits);
        });
        let info = crate::ui::scroll::take().expect("long text preview reports vertical scroll");
        assert!(!info.horizontal);
        assert!(info.max() > 0.0);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].action, Action::Clip(ClipAction::ClosePreview));
        // Scrolling text preview moves vertical text scroll, never the saved horizontal strip scroll.
        assert!(panel.on_wheel(-120));
        assert_eq!(panel.scroll, 88.0);
        if let Some(ExpandedPreview { content: PreviewContent::Text { scroll, text, .. }, .. }) = &panel.preview {
            assert!(*scroll > 0.0);
            assert_eq!(text, &long_text);
        } else {
            panic!("expected text preview");
        }

        panel.finish_close_preview();
        assert_eq!(panel.tab, Some(ClipKind::Text));
        assert_eq!(panel.search.text, "Line");
        assert_eq!(panel.scroll, 88.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn expanded_preview_fit_uses_full_island_area_without_cropping_or_upscaling() {
        let slot = RectF { x: 18.0, y: 18.0, w: 524.0, h: 224.0 };
        // 16:9 1920x1080 fills height (224 DIP), centered horizontally.
        let r16 = fitted_image((1920, 1080), slot, 1.5);
        assert!((r16.h - 224.0).abs() < 0.05);
        assert!((r16.w / r16.h - 16.0 / 9.0).abs() < 0.002);
        assert!(((r16.x - slot.x) - (slot.x + slot.w - (r16.x + r16.w))).abs() < 0.05);

        // 21:9 ultrawide 3440x1440 fits completely inside 524x224 without cropping.
        let r21 = fitted_image((3440, 1440), slot, 1.5);
        assert!(r21.w <= slot.w + 0.01 && r21.h <= slot.h + 0.01);
        assert!((r21.w / r21.h - 3440.0 / 1440.0).abs() < 0.002);

        // Portrait 1080x1920 fits height without cropping.
        let rp = fitted_image((1080, 1920), slot, 1.5);
        assert!((rp.h - 224.0).abs() < 0.05);
        assert!((rp.w / rp.h - 9.0 / 16.0).abs() < 0.002);

        // Small image 120x80 never upscales past 1:1 physical pixels.
        let rs = fitted_image((120, 80), slot, 2.0);
        assert!((rs.w - 60.0).abs() < 0.01 && (rs.h - 40.0).abs() < 0.01);
    }

    #[test]
    fn image_and_text_cards_keep_left_click_copy_and_right_click_opens_full_island_preview() {
        use crate::ui::painter::shot;
        let d = temp_clip_dir("hit-actions");
        let mut panel = ClipPanel::pending_in(d.clone(), 10);
        panel.loaded = true;
        panel.store.items = vec![
            ClipItem { id: 1, kind: ClipKind::Text, text: Some("hello".into()), files: vec![], image_file: None, pinned: false, at_ms: 300, private: false, app: None },
            ClipItem { id: 2, kind: ClipKind::Image, text: None, files: vec![], image_file: Some("2.png".into()), pinned: false, at_ms: 200, private: false, app: None },
            ClipItem { id: 3, kind: ClipKind::Files, text: None, files: vec!["C:\\a.txt".into()], image_file: None, pinned: false, at_ms: 100, private: false, app: None },
        ];
        let area = RectF { x: 16.0, y: 46.0, w: 528.0, h: 198.0 };
        let mut hits = Vec::new();
        let dev = shot::device();
        shot::drawn(&dev, (560, 260), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            panel.draw(p, area, &mut hits);
        });
        // All card bodies emit Copy(id) so left-click copies and drag-out drags out.
        assert!(hits.iter().any(|h| h.action == Action::Clip(ClipAction::Copy(1))));
        assert!(hits.iter().any(|h| h.action == Action::Clip(ClipAction::Copy(2))));
        assert!(hits.iter().any(|h| h.action == Action::Clip(ClipAction::Copy(3))));
        assert!(hits.iter().any(|h| h.action == Action::Clip(ClipAction::Pin(2, true))));
        assert!(hits.iter().any(|h| h.action == Action::Clip(ClipAction::Delete(2))));

        // Full-island image preview hides header/cards/scrollbar and emits only ClosePreview.
        assert!(panel.open_preview(2, None, HWND::default()));
        assert!(panel.full_island());
        let full = RectF { x: 0.0, y: 0.0, w: 560.0, h: 260.0 };
        let mut preview_hits = Vec::new();
        let _ = crate::ui::scroll::take();
        shot::drawn(&dev, (560, 260), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            panel.draw(p, full, &mut preview_hits);
        });
        assert_eq!(preview_hits.len(), 1);
        assert_eq!(preview_hits[0].action, Action::Clip(ClipAction::ClosePreview));
        assert_eq!(preview_hits[0].rect, full);
        assert!(crate::ui::scroll::take().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_clipboard() {
        use crate::ui::painter::shot;
        let now = now_unix_ms();
        let item = |id: u64, kind, text: &str, ago: i64, pinned| ClipItem { id, kind, text: Some(text.into()), files: Vec::new(), image_file: None, pinned, at_ms: now - ago * 60_000, private: false , app: None};
        let mut c = ClipPanel::pending_in(dir_path(), 50);
        c.loaded = true;
        c.store = ClipStore::new(50);
        c.store.items = vec![
            item(1, ClipKind::Text, "Bread, olive oil, tomatoes and two lemons for Friday", 1, false),
            ClipItem { text: None, image_file: Some("x".into()), ..item(2, ClipKind::Image, "", 6, false) },
            item(3, ClipKind::Link, "https://github.com/mdrumanbadsha35-a11y/Skerrin", 14, true),
            ClipItem { text: None, files: vec!["D:\\Trip\\Plan.pdf".into()], ..item(4, ClipKind::Files, "", 50, false) },
            item(5, ClipKind::Text, "The train leaves at 9:42 from platform 3", 200, false),
        ];
        shot::tab(PanelId::Clipboard, |p, area, hits| {
            c.thumbs.insert(2, shot::landscape(p, 320, 200, 1));
            c.draw(p, area, hits);
        });
    }
}
