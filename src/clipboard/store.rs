//! Clipboard history: newest first, pinned items kept, unpinned capped,
//! saved as JSON in the data folder (atomic temp-then-rename).

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::kept;

pub const MAX_TEXT_BYTES: usize = 1 << 20;
pub const MAX_IMAGE_BYTES: usize = 25 << 20;
pub const MAX_IMAGE_DIR_BYTES: u64 = 200 << 20;
/// All kept text together; keeps the history file small.
pub const MAX_TOTAL_TEXT_BYTES: usize = 20 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    Text,
    Link,
    Image,
    Files,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: u64,
    pub kind: ClipKind,
    pub text: Option<String>,
    pub files: Vec<String>,
    pub image_file: Option<String>,
    pub pinned: bool,
    pub at_ms: i64,
    /// Copied from a password manager or an app that asked to stay out of
    /// history: shown masked, kept encrypted on disk, never searched.
    #[serde(default)]
    pub private: bool,
    /// The program it was copied from (file name), when known.
    #[serde(default)]
    pub app: Option<String>,
}

/// Result of merging disk-loaded clipboard history with early in-memory captures.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MergeResult {
    /// `(old_id, new_id)` pairs for early items whose IDs changed during merge.
    pub rekeyed_ids: Vec<(u64, u64)>,
    /// Next unique item ID strictly greater than all merged and loaded IDs.
    pub next_id: u64,
    /// Image filenames dropped due to pre-load clear/skip or capacity pruning.
    pub dropped_images: Vec<String>,
}

#[derive(Debug, Default)]
pub struct ClipStore {
    /// Newest first.
    pub items: Vec<ClipItem>,
    max_unpinned: usize,
}

impl ClipStore {
    pub fn new(max_unpinned: usize) -> Self {
        ClipStore { items: Vec::new(), max_unpinned }
    }

    /// Adds `item` as the newest. Copying the same thing again bumps the
    /// newest item instead of duplicating it. Returns image files that
    /// pruning dropped, for the caller to delete.
    pub fn add(&mut self, item: ClipItem) -> Vec<String> {
        if let Some(top) = self.items.first_mut() {
            if same_content(top, &item) {
                top.at_ms = item.at_ms;
                return Vec::new();
            }
        }
        self.items.insert(0, item);
        self.prune()
    }

    fn prune(&mut self) -> Vec<String> {
        let mut unpinned = 0;
        let mut dropped = Vec::new();
        self.items.retain(|i| {
            if i.pinned {
                return true;
            }
            unpinned += 1;
            if unpinned <= self.max_unpinned {
                return true;
            }
            dropped.extend(i.image_file.clone());
            false
        });
        self.cap_text();
        dropped
    }

    /// Drops the oldest unpinned text items until all text fits the budget.
    fn cap_text(&mut self) {
        let len = |i: &ClipItem| i.text.as_ref().map_or(0, |t| t.len());
        let mut total: usize = self.items.iter().map(len).sum();
        while total > MAX_TOTAL_TEXT_BYTES {
            let Some(at) = self.items.iter().skip(1).rposition(|i| !i.pinned && len(i) > 0).map(|p| p + 1) else { break };
            total -= len(&self.items[at]);
            self.items.remove(at);
        }
    }

    /// Changes the cap on unpinned items; returns pruned image files.
    pub fn set_max(&mut self, max_unpinned: usize) -> Vec<String> {
        self.max_unpinned = max_unpinned;
        self.prune()
    }

    pub fn pin(&mut self, id: u64, on: bool) {
        if let Some(i) = self.items.iter_mut().find(|i| i.id == id) {
            i.pinned = on;
        }
    }

    /// Removes an item; returns its image file, if any, for deletion.
    pub fn remove(&mut self, id: u64) -> Option<String> {
        let at = self.items.iter().position(|i| i.id == id)?;
        self.items.remove(at).image_file
    }

    pub fn clear_unpinned(&mut self) -> Vec<String> {
        let mut dropped = Vec::new();
        self.items.retain(|i| {
            if !i.pinned {
                dropped.extend(i.image_file.clone());
            }
            i.pinned
        });
        dropped
    }

    /// Items whose text or file names contain `q` (any case), in `tab`.
    pub fn search(&self, q: &str, tab: Option<ClipKind>) -> Vec<&ClipItem> {
        let q = q.trim().to_lowercase();
        self.items
            .iter()
            .filter(|i| tab.is_none_or(|t| i.kind == t))
            .filter(|i| {
                q.is_empty()
                    || !i.private && i.text.as_ref().is_some_and(|t| t.to_lowercase().contains(&q))
                    || i.files.iter().any(|f| f.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Writes `<path>.tmp`, then renames it over `path`.
    /// Private text is sealed (DPAPI) first; if sealing fails the text is
    /// left out rather than written in the clear.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let items: Vec<ClipItem> = self
            .items
            .iter()
            .map(|i| match (&i.text, i.private) {
                (Some(t), true) => ClipItem { text: super::secret::seal(t), ..i.clone() },
                _ => i.clone(),
            })
            .collect();
        let json = serde_json::to_vec(&items).map_err(io::Error::other)?;
        kept::write(path, json)
    }

    /// Merges disk-loaded `loaded` items with any early captures already in
    /// `self.items` (newest first). Preserves pinned items, deduplicates using
    /// `same_content`, enforces `max_unpinned` and `MAX_TOTAL_TEXT_BYTES`, and
    /// guarantees unique IDs strictly above all loaded IDs.
    pub fn merge_loaded(
        &mut self,
        loaded: Vec<ClipItem>,
        max_unpinned: usize,
        cleared_unpinned: bool,
        skipped_apps: &[String],
    ) -> MergeResult {
        let early = std::mem::take(&mut self.items);
        let loaded_max_id = loaded.iter().map(|i| i.id).max().unwrap_or(0);
        let mut dropped_images = Vec::new();

        let mut base_loaded = Vec::with_capacity(loaded.len());
        for item in loaded {
            let drop_for_clear = cleared_unpinned && !item.pinned;
            let drop_for_skip = !item.pinned
                && item.app.as_deref().is_some_and(|a| skipped_apps.iter().any(|s| s.eq_ignore_ascii_case(a)));
            if drop_for_clear || drop_for_skip {
                dropped_images.extend(item.image_file);
            } else {
                base_loaded.push(item);
            }
        }

        self.items = base_loaded;
        self.max_unpinned = max_unpinned;
        dropped_images.extend(self.prune());

        let mut next_id = loaded_max_id + 1;
        let mut rekeyed_ids = Vec::new();
        for mut item in early.into_iter().rev() {
            let old_id = item.id;
            if let Some(top) = self.items.first_mut()
                && same_content(top, &item)
            {
                top.at_ms = item.at_ms;
                if item.pinned {
                    top.pinned = true;
                }
                if old_id != top.id {
                    rekeyed_ids.push((old_id, top.id));
                }
                continue;
            }
            if item.id <= loaded_max_id || self.items.iter().any(|i| i.id == item.id) {
                item.id = next_id;
                next_id += 1;
                rekeyed_ids.push((old_id, item.id));
            } else {
                next_id = next_id.max(item.id + 1);
            }
            dropped_images.extend(self.add(item));
        }

        let max_present = self.items.iter().map(|i| i.id).max().unwrap_or(0);
        next_id = next_id.max(max_present + 1);
        MergeResult { rekeyed_ids, next_id, dropped_images }
    }

    /// A missing or unreadable file gives an empty history.
    pub fn load(path: &Path, max: usize) -> ClipStore {
        let items = kept::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<ClipItem>>(&b).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|i| match (&i.text, i.private) {
                // Unreadable sealed text (another account) is dropped.
                (Some(t), true) => super::secret::unseal(t).map(|t| ClipItem { text: Some(t), ..i }),
                _ => Some(i),
            })
            .collect();
        let mut s = ClipStore { items, max_unpinned: max };
        s.prune();
        s
    }
}

fn same_content(a: &ClipItem, b: &ClipItem) -> bool {
    a.kind == b.kind && a.text == b.text && a.files == b.files && a.kind != ClipKind::Image
}

/// `Link` for a lone http(s) URL, otherwise `Text`.
pub fn classify_text(s: &str) -> ClipKind {
    let t = s.trim();
    let url = (t.starts_with("https://") || t.starts_with("http://")) && !t.contains(char::is_whitespace);
    if url { ClipKind::Link } else { ClipKind::Text }
}

pub fn accept_text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= MAX_TEXT_BYTES
}

/// Image files to delete, oldest unpinned first, until the rest fit `cap`.
/// Each entry is (file, bytes, pinned, copied at).
pub fn prune_images(sizes: &[(String, u64, bool, i64)], cap: u64) -> Vec<String> {
    let mut total: u64 = sizes.iter().map(|s| s.1).sum();
    let mut old: Vec<_> = sizes.iter().filter(|s| !s.2).collect();
    old.sort_by_key(|s| s.3);
    let mut out = Vec::new();
    for (file, bytes, _, _) in old {
        if total <= cap {
            break;
        }
        total -= bytes;
        out.push(file.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, s: &str) -> ClipItem {
        ClipItem { id, kind: classify_text(s), text: Some(s.into()), files: vec![], image_file: None, pinned: false, at_ms: id as i64, private: false , app: None}
    }

    fn image(id: u64, file: &str) -> ClipItem {
        ClipItem { id, kind: ClipKind::Image, text: None, files: vec![], image_file: Some(file.into()), pinned: false, at_ms: id as i64, private: false , app: None}
    }

    fn secret(id: u64, s: &str) -> ClipItem {
        ClipItem { private: true, ..text(id, s) }
    }

    #[test]
    fn private_text_is_never_saved_as_plain_text() {
        let d = temp_dir("private");
        let path = d.join("clipboard.json");
        let mut s = ClipStore::new(10);
        s.add(secret(1, "hunter2-secret"));
        s.save(&path).unwrap();
        let raw = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        assert!(!raw.contains("hunter2"), "{raw}");
        let back = ClipStore::load(&path, 10);
        assert_eq!(back.items[0].text.as_deref(), Some("hunter2-secret"));
        assert!(back.items[0].private);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn search_never_matches_private_text() {
        let mut s = ClipStore::new(10);
        s.add(secret(1, "hunter2"));
        assert!(s.search("hunter", None).is_empty());
        assert_eq!(s.search("", None).len(), 1, "still listed");
    }

    #[test]
    fn total_text_is_capped_oldest_unpinned_first() {
        let mut s = ClipStore::new(100);
        let big = "a".repeat(MAX_TEXT_BYTES);
        let n = (MAX_TOTAL_TEXT_BYTES / MAX_TEXT_BYTES) + 3;
        s.add(text(0, &format!("pinned{big}")));
        s.pin(0, true);
        for i in 1..=n {
            s.add(text(i as u64, &format!("{i}{big}")));
        }
        let total: usize = s.items.iter().filter_map(|i| i.text.as_ref()).map(|t| t.len()).sum();
        assert!(total <= MAX_TOTAL_TEXT_BYTES + MAX_TEXT_BYTES + 8, "{total}");
        assert!(s.items.iter().any(|i| i.id == 0), "pinned kept");
        assert!(!s.items.iter().any(|i| i.id == 1), "oldest unpinned dropped");
        assert!(s.items.iter().any(|i| i.id == n as u64), "newest kept");
    }

    #[test]
    fn lowering_the_cap_prunes_and_returns_images() {
        let mut s = ClipStore::new(5);
        s.add(image(1, "a.png"));
        s.add(text(2, "b"));
        s.add(text(3, "c"));
        assert_eq!(s.set_max(2), vec!["a.png".to_string()]);
        assert_eq!(s.items.len(), 2);
    }

    #[test]
    fn add_dedupes_against_newest() {
        let mut s = ClipStore::new(10);
        s.add(text(1, "a"));
        s.add(text(2, "b"));
        s.add(text(3, "b"));
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.items[0].text.as_deref(), Some("b"));
        assert_eq!(s.items[0].at_ms, 3, "bumped to the newest time");
        s.add(text(4, "a"));
        assert_eq!(s.items.len(), 3, "only the newest item is compared");
    }

    #[test]
    fn prune_keeps_pinned_and_caps_unpinned_at_max() {
        let mut s = ClipStore::new(3);
        s.add(text(1, "one"));
        s.pin(1, true);
        for (i, t) in ["two", "three", "four", "five"].iter().enumerate() {
            s.add(text(i as u64 + 2, t));
        }
        assert_eq!(s.items.len(), 4);
        assert!(s.items.iter().any(|i| i.id == 1 && i.pinned));
        assert!(!s.items.iter().any(|i| i.id == 2), "oldest unpinned pruned");
    }

    #[test]
    fn pruned_images_are_returned_for_deletion() {
        let mut s = ClipStore::new(1);
        s.add(image(1, "a.png"));
        assert_eq!(s.add(text(2, "x")), vec!["a.png".to_string()]);
    }

    #[test]
    fn remove_and_clear_return_image_files() {
        let mut s = ClipStore::new(10);
        s.add(image(1, "a.png"));
        s.add(image(2, "b.png"));
        s.add(text(3, "keep"));
        s.pin(3, true);
        assert_eq!(s.remove(1), Some("a.png".into()));
        assert_eq!(s.clear_unpinned(), vec!["b.png".to_string()]);
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn classify_link_vs_text() {
        assert_eq!(classify_text("https://x.y/z"), ClipKind::Link);
        assert_eq!(classify_text("  http://x.y  "), ClipKind::Link);
        assert_eq!(classify_text("see https://x.y"), ClipKind::Text);
        assert_eq!(classify_text("ftp://x.y"), ClipKind::Text);
    }

    #[test]
    fn rejects_text_over_1mib() {
        assert!(accept_text("hi"));
        assert!(!accept_text(""));
        assert!(!accept_text(" \n\t "));
        assert!(!accept_text(&"a".repeat(MAX_TEXT_BYTES + 1)));
        assert!(accept_text(&"a".repeat(MAX_TEXT_BYTES)));
    }

    #[test]
    fn search_is_case_insensitive_and_filters_tab() {
        let mut s = ClipStore::new(10);
        s.add(text(1, "Hello World"));
        s.add(text(2, "https://hello.example"));
        s.add(ClipItem { id: 3, kind: ClipKind::Files, text: None, files: vec![r"C:\x\HELLO.txt".into()], image_file: None, pinned: false, at_ms: 3, private: false , app: None});
        assert_eq!(s.search("hello", None).len(), 3);
        let links = s.search("HELLO", Some(ClipKind::Link));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].id, 2);
        assert_eq!(s.search("", Some(ClipKind::Text)).len(), 1);
    }

    #[test]
    fn prune_images_removes_oldest_unpinned_until_under_cap() {
        let sizes = vec![
            ("old.png".to_string(), 50, false, 1),
            ("pinned.png".to_string(), 50, true, 0),
            ("mid.png".to_string(), 50, false, 2),
            ("new.png".to_string(), 50, false, 3),
        ];
        assert_eq!(prune_images(&sizes, 120), vec!["old.png".to_string(), "mid.png".to_string()]);
        assert!(prune_images(&sizes, 500).is_empty());
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("np-clip-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn save_is_atomic_temp_then_rename() {
        let d = temp_dir("save");
        let path = d.join("clipboard.json");
        let mut s = ClipStore::new(10);
        s.add(text(1, "a"));
        s.add(image(2, "b.png"));
        s.save(&path).unwrap();
        assert!(!d.join("clipboard.json.tmp").exists());
        let back = ClipStore::load(&path, 10);
        assert_eq!(back.items, s.items);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_file_loads_empty() {
        let d = temp_dir("corrupt");
        let path = d.join("clipboard.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(ClipStore::load(&path, 10).items.is_empty());
        assert!(ClipStore::load(&d.join("missing.json"), 10).items.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn merge_loaded_orders_newest_first_deduplicates_and_keeps_unique_next_id() {
        let mut s = ClipStore::new(10);
        // Two early captures (oldest = dup of disk top, newest = brand new).
        s.add(ClipItem { id: 1, at_ms: 200, ..text(1, "disk-top") });
        s.add(ClipItem { id: 2, at_ms: 300, ..text(2, "early-new") });

        let loaded = vec![
            ClipItem { id: 10, at_ms: 100, ..text(10, "disk-top") },
            ClipItem { id: 4, at_ms: 50, ..text(4, "disk-old") },
        ];
        let res = s.merge_loaded(loaded, 10, false, &[]);

        let texts: Vec<&str> = s.items.iter().filter_map(|i| i.text.as_deref()).collect();
        assert_eq!(texts, ["early-new", "disk-top", "disk-old"]);
        // Duplicate bumped top's timestamp instead of creating a duplicate card.
        assert_eq!(s.items[1].id, 10);
        assert_eq!(s.items[1].at_ms, 200);
        // New early item got a strictly unique ID > loaded_max_id (10).
        assert_eq!(s.items[0].id, 11);
        assert_eq!(res.next_id, 12);
        assert!(res.rekeyed_ids.contains(&(1, 10)));
        assert!(res.rekeyed_ids.contains(&(2, 11)));
    }

    #[test]
    fn merge_loaded_preserves_pinned_respects_max_items_and_20mib_text_cap() {
        // Part 1: configured max_items + pinned preservation.
        let mut s = ClipStore::new(2);
        s.add(ClipItem { id: 1, at_ms: 500, ..text(1, "early") });
        let loaded = vec![
            ClipItem { id: 5, at_ms: 400, ..text(5, "u1") },
            ClipItem { id: 4, pinned: true, at_ms: 100, ..text(4, "pinned-disk") },
            ClipItem { id: 3, at_ms: 200, ..image(3, "3.png") },
        ];
        let res = s.merge_loaded(loaded, 2, false, &[]);
        let texts: Vec<&str> = s.items.iter().filter_map(|i| i.text.as_deref()).collect();
        assert_eq!(texts, ["early", "u1", "pinned-disk"]);
        assert_eq!(res.dropped_images, vec!["3.png".to_string()]);

        // Part 2: 20 MiB text cap during merge keeps pinned + newest unpinned.
        let mut big = ClipStore::new(100);
        let chunk = "x".repeat(MAX_TEXT_BYTES);
        let mut loaded_big = Vec::new();
        for i in 1..=25u64 {
            let mut it = text(i, &format!("{i}:{chunk}"));
            it.pinned = i == 25;
            loaded_big.push(it);
        }
        big.merge_loaded(loaded_big, 100, false, &[]);
        let total: usize = big.items.iter().filter_map(|i| i.text.as_ref()).map(String::len).sum();
        assert!(total <= MAX_TOTAL_TEXT_BYTES);
        assert!(big.items.iter().any(|i| i.id == 25 && i.pinned));
    }

    #[test]
    fn preload_clear_unpinned_and_skip_app_apply_to_loaded_history_safely() {
        let mut s = ClipStore::new(10);
        s.add(ClipItem { id: 1, pinned: true, app: Some("keep.exe".into()), ..text(1, "early-pinned") });
        let loaded = vec![
            ClipItem { id: 10, pinned: true, app: Some("bad.exe".into()), ..text(10, "disk-pinned") },
            ClipItem { id: 9, pinned: false, app: Some("bad.exe".into()), ..image(9, "9.png") },
            ClipItem { id: 8, pinned: false, app: Some("good.exe".into()), ..image(8, "8.png") },
        ];
        // ClearUnpinned drops all unpinned loaded items and returns their images.
        let mut s_clear = ClipStore::new(10);
        s_clear.items = s.items.clone();
        let res_clear = s_clear.merge_loaded(loaded.clone(), 10, true, &[]);
        assert_eq!(s_clear.items.len(), 2);
        assert!(s_clear.items.iter().all(|i| i.pinned));
        assert_eq!(res_clear.dropped_images, vec!["9.png".to_string(), "8.png".to_string()]);

        // SkipApp drops only unpinned loaded items from skipped apps.
        let res_skip = s.merge_loaded(loaded, 10, false, &["BAD.EXE".to_string()]);
        assert_eq!(s.items.len(), 3);
        assert!(s.items.iter().any(|i| i.id == 10 && i.pinned));
        assert!(s.items.iter().any(|i| i.id == 8));
        assert_eq!(res_skip.dropped_images, vec!["9.png".to_string()]);
    }

    #[test]
    fn dpapi_private_entries_round_trip_through_load_and_merge() {
        let d = temp_dir("dpapi-merge");
        let path = d.join("history.json");
        let mut disk = ClipStore::new(10);
        disk.add(ClipItem { id: 7, private: true, ..text(7, "top-secret-password") });
        disk.save(&path).unwrap();

        let loaded = ClipStore::load(&path, 10).items;
        let mut target = ClipStore::new(10);
        target.add(text(1, "public-early"));
        target.merge_loaded(loaded, 10, false, &[]);

        assert_eq!(target.items.len(), 2);
        let secret = target.items.iter().find(|i| i.private).unwrap();
        assert_eq!(secret.text.as_deref(), Some("top-secret-password"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
