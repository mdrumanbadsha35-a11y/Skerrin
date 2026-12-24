//! What is opened from Search, and after typing what: so the next time it comes
//! first. Kept in `data\`, sealed for this Windows account, and never sent
//! anywhere; clearing the recent ones clears it too.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::Target;
use super::matching::fold;
use crate::clipboard::secret::{seal, unseal};
use crate::{kept, log};

const MOST: usize = 200;
const TYPED_MOST: usize = 5;
const DAY_MS: i64 = 86_400_000;
/// After so long, half of a habit is forgotten.
const HALF_DAYS: f64 = 21.0;
/// What was opened after the same letters before stands above a better name.
const LEARNED: i32 = 16;
const OFTEN_MOST: f64 = 8.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Habit {
    what: String,
    /// How often, worth less with time, as it was at `at_ms`.
    times: f64,
    at_ms: i64,
    /// What was typed, the last first.
    typed: Vec<String>,
}

impl Habit {
    fn now(&self, now_ms: i64) -> f64 {
        let days = (now_ms - self.at_ms).max(0) as f64 / DAY_MS as f64;
        self.times * 0.5f64.powf(days / HALF_DAYS)
    }
}

#[derive(Default)]
pub struct Habits {
    all: Vec<Habit>,
    file: Option<PathBuf>,
}

/// None: nothing one would open again by the same letters.
fn key(t: &Target) -> Option<String> {
    match t {
        Target::App(id) => Some(format!("app {id}")),
        Target::Page(address) => Some(format!("page {address}")),
        Target::File(path) => Some(format!("file {path}")),
        Target::Web(_) | Target::Answer(_) => None,
    }
}

impl Habits {
    pub fn load(file: PathBuf) -> Habits {
        let sealed: String = kept::load(&file);
        let all = unseal(&sealed).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Habits { all, file: Some(file) }
    }

    /// `t` was opened after typing `query` (empty: picked without).
    pub fn add(&mut self, t: &Target, query: &str, now_ms: i64) {
        let Some(what) = key(t) else { return };
        let query = fold(query.trim());
        let mut h = match self.all.iter().position(|h| h.what == what) {
            Some(i) => self.all.remove(i),
            None => Habit { what, times: 0.0, at_ms: now_ms, typed: Vec::new() },
        };
        h.times = h.now(now_ms) + 1.0;
        h.at_ms = now_ms;
        if !query.is_empty() {
            h.typed.retain(|q| *q != query);
            h.typed.insert(0, query);
            h.typed.truncate(TYPED_MOST);
        }
        self.all.insert(0, h);
        self.all.truncate(MOST);
        self.save();
    }

    /// Whether `t` was opened after typing what `query` begins.
    pub fn learned(&self, t: &Target, query: &str) -> bool {
        let query = fold(query.trim());
        let known = |h: &Habit| h.typed.iter().any(|q| q.starts_with(&query));
        !query.is_empty() && key(t).is_some_and(|k| self.all.iter().any(|h| h.what == k && known(h)))
    }

    /// How much higher `t` stands for `query` than its name alone would put it.
    pub fn lift(&self, t: &Target, query: &str, now_ms: i64) -> i32 {
        let Some(h) = key(t).and_then(|k| self.all.iter().find(|h| h.what == k)) else { return 0 };
        let often = ((h.now(now_ms) + 1.0).log2() * 3.0).min(OFTEN_MOST) as i32;
        often + if self.learned(t, query) { LEARNED } else { 0 }
    }

    /// The ids of the apps opened most, the first the most.
    pub fn often(&self, now_ms: i64) -> Vec<String> {
        let mut apps: Vec<(&str, f64)> = self.all.iter().filter_map(|h| Some((h.what.strip_prefix("app ")?, h.now(now_ms)))).collect();
        apps.sort_by(|a, b| b.1.total_cmp(&a.1));
        apps.into_iter().map(|(id, _)| id.to_string()).collect()
    }

    pub fn clear(&mut self) {
        self.all.clear();
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let Some(sealed) = serde_json::to_string(&self.all).ok().and_then(|s| seal(&s)) else { return };
        if let Err(e) = kept::save(file, &sealed) {
            log::debug(&format!("keeping what search has learned failed: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> Target {
        Target::App(id.into())
    }

    #[test]
    fn what_was_opened_after_the_same_letters_is_lifted_most() {
        let mut h = Habits::default();
        h.add(&app("code"), "vs", 0);
        assert!(h.lift(&app("code"), "v", 0) > LEARNED, "already with its first letter");
        assert!(h.lift(&app("code"), "co", 0) < LEARNED, "other letters: only a little");
        assert_eq!(h.lift(&app("other"), "vs", 0), 0);
        assert_eq!(key(&Target::Web("x".into())), None);
    }

    #[test]
    fn habits_fade_and_the_newer_one_wins() {
        let mut h = Habits::default();
        (0..6).for_each(|_| h.add(&app("old"), "", 0));
        (0..3).for_each(|_| h.add(&app("new"), "", 60 * DAY_MS));
        assert_eq!(h.often(0)[0], "old");
        assert_eq!(h.often(61 * DAY_MS), ["new", "old"]);
        assert!(h.lift(&app("old"), "o", 400 * DAY_MS) < 2);
    }

    #[test]
    fn it_is_kept_sealed_and_limited_and_can_be_cleared() {
        let file = kept::test_file("habits");
        let mut h = Habits::load(file.clone());
        for i in 0..MOST + 20 {
            h.add(&app(&format!("secret{i}")), "abc", i as i64);
        }
        assert!(!String::from_utf8_lossy(&std::fs::read(&file).unwrap()).contains("secret"));
        let mut again = Habits::load(file.clone());
        assert_eq!((again.all.len(), again.all == h.all), (MOST, true));
        again.clear();
        assert!(Habits::load(file.clone()).all.is_empty());
        std::fs::remove_file(&file).unwrap();
    }
}
