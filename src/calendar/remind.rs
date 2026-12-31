//! Reminders: kept in `data\reminders.json`, said once when their time comes
//! (or as soon as the app runs again after it).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetLocalTime;

use super::dates::{Day, distance};
use super::every::Every;
use super::words::DAY_MIN;
use crate::events::{AppEvent, EventSender};
use crate::{kept, log, net};

pub const MOST: usize = 200;
/// Those that were said stay in the calendar this long.
const KEEP: i64 = 7 * DAY_MIN;
/// The clock is looked at at least this often: the PC may have slept, or the
/// clock been set.
const LOOK: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reminder {
    pub what: String,
    /// Minutes of local time since 1970.
    pub at: i64,
    /// The island has said it, and the user has seen the Calendar tab since.
    #[serde(default)]
    pub said: bool,
    #[serde(default)]
    pub seen: bool,
    /// It comes again. Only the next one is kept; once said it is one of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<Every>,
}

impl Reminder {
    pub fn day(&self) -> Day {
        Day::from_number(self.at.div_euclid(DAY_MIN))
    }

    /// Itself or a later one of it, as it will be on `d`.
    fn on(&self, d: Day) -> Option<Reminder> {
        let later = || self.every.is_some_and(|e| e.is_on(self.day(), d));
        (self.day() == d || later()).then(|| Reminder { at: d.number() * DAY_MIN + self.at.rem_euclid(DAY_MIN), ..self.clone() })
    }
}

/// Now, as reminders count.
pub fn now() -> i64 {
    let t = unsafe { GetLocalTime() };
    Day::today().number() * DAY_MIN + i64::from(t.wHour) * 60 + i64::from(t.wMinute)
}

/// Counts changes: a wait begun before the last one is over.
static WAIT: AtomicU64 = AtomicU64::new(0);

pub struct Reminders {
    list: Vec<Reminder>,
    file: Option<PathBuf>,
    tx: Option<EventSender>,
    /// True once `file` has been loaded (or for in-memory instances without a file).
    loaded: bool,
    /// True when pre-load changes need saving as soon as `merge_loaded` completes.
    dirty: bool,
}

impl Default for Reminders {
    fn default() -> Self {
        Reminders { list: Vec::new(), file: None, tx: None, loaded: true, dirty: false }
    }
}

impl Reminders {
    /// Those kept in `file` synchronously; `ReminderDue` comes when one's time has come.
    #[cfg(test)]
    pub fn load(file: PathBuf, tx: Option<EventSender>) -> Reminders {
        let r = Reminders {
            list: without_old(&kept::load::<Vec<Reminder>>(&file), now()),
            file: Some(file),
            tx,
            loaded: true,
            dirty: false,
        };
        r.wait();
        r
    }

    /// Creates an empty pending store backed by `file` without touching disk yet.
    /// Saves are deferred until `merge_loaded` completes so existing data on disk
    /// is never overwritten.
    pub fn pending(file: PathBuf, tx: Option<EventSender>) -> Reminders {
        Reminders { list: Vec::new(), file: Some(file), tx, loaded: false, dirty: false }
    }

    /// Loads `file` on a one-shot background worker and returns a pending
    /// handle immediately. Delivers `AppEvent::RemindersLoaded` on `tx`.
    pub fn start(file: PathBuf, tx: EventSender) -> Reminders {
        let path = file.clone();
        let deliver = tx.clone();
        net::spawn("reminders-load", move || {
            let loaded = without_old(&kept::load::<Vec<Reminder>>(&path), now());
            deliver.send(AppEvent::RemindersLoaded(loaded));
        });
        Reminders::pending(file, Some(tx))
    }

    /// Merges disk reminders delivered by the background loader with any
    /// changes made before loading finished, deduplicating by `(at, what)`,
    /// preserving newly added reminders up to `MOST`, flushing deferred saves,
    /// and re-arming the reminder timer.
    pub fn merge_loaded(&mut self, loaded: Vec<Reminder>, now: i64) {
        let pending = std::mem::take(&mut self.list);
        let mut kept_pending = without_old(&pending, now);
        let mut seen_keys: Vec<(i64, String)> = Vec::with_capacity(kept_pending.len());
        kept_pending.retain(|r| {
            let key = (r.at, r.what.clone());
            if seen_keys.contains(&key) {
                false
            } else {
                seen_keys.push(key);
                true
            }
        });
        if kept_pending.len() > MOST {
            kept_pending.truncate(MOST);
        }
        let room = MOST.saturating_sub(kept_pending.len());

        let kept_loaded = without_old(&loaded, now);
        let mut merged_loaded: Vec<Reminder> = Vec::with_capacity(kept_loaded.len().min(room));
        for r in kept_loaded {
            let key = (r.at, r.what.clone());
            if seen_keys.contains(&key) {
                continue;
            }
            seen_keys.push(key);
            merged_loaded.push(r);
        }
        if merged_loaded.len() > room {
            let mut over = merged_loaded.len() - room;
            merged_loaded.retain(|r| {
                if over > 0 && r.said {
                    over -= 1;
                    false
                } else {
                    true
                }
            });
            merged_loaded.truncate(room);
        }

        let mut merged = kept_pending;
        merged.extend(merged_loaded);
        merged.sort_by_key(|r| r.at);
        self.list = merged;
        self.loaded = true;
        if self.dirty {
            self.save();
        }
        self.wait();
    }

    /// Those of a day, the first one first; also later ones of those that
    /// come again.
    pub fn on(&self, d: Day) -> Vec<Reminder> {
        let mut all: Vec<Reminder> = self.list.iter().filter_map(|r| r.on(d)).collect();
        all.sort_by_key(|r| r.at);
        all
    }

    /// Whether `d` gets a dot. A daily one would put a dot under every day.
    pub fn marks(&self, d: Day) -> bool {
        self.list.iter().any(|r| !r.said && (r.day() == d || r.every != Some(Every::Days(1)) && r.on(d).is_some()))
    }

    /// The one that is at `at` with these words, or of which that is a later one.
    fn place(&self, at: i64, what: &str) -> Option<usize> {
        let d = Day::from_number(at.div_euclid(DAY_MIN));
        let is = |r: &Reminder| r.what == what && r.on(d).is_some_and(|o| o.at == at);
        self.list.iter().position(|r| r.at == at && r.what == what).or_else(|| self.list.iter().position(is))
    }

    /// The next ones to come.
    pub fn next(&self) -> impl Iterator<Item = &Reminder> {
        self.list.iter().filter(|r| !r.said)
    }

    /// Said, but the user may not have been there.
    pub fn unseen(&self) -> bool {
        self.list.iter().any(|r| r.said && !r.seen)
    }

    /// False when there are too many already.
    pub fn add(&mut self, what: &str, at: i64, every: Option<Every>) -> bool {
        if self.list.len() >= MOST {
            return false;
        }
        self.insert(Reminder { what: what.into(), at, said: false, seen: false, every });
        self.changed();
        true
    }

    fn insert(&mut self, new: Reminder) {
        let place = self.list.partition_point(|r| r.at <= new.at);
        self.list.insert(place, new);
    }

    /// Says the one said at `at` again at `then`; it moves there, so the day's
    /// list has it once.
    pub fn snooze(&mut self, at: i64, what: &str, then: i64) {
        if let Some(i) = self.list.iter().position(|r| r.at == at && r.what == what && r.said) {
            self.list.remove(i);
        }
        self.insert(Reminder { what: what.into(), at: then, said: false, seen: false, every: None });
        self.changed();
    }

    /// The user has dealt with the one said at `at`.
    pub fn done(&mut self, at: i64, what: &str) {
        if let Some(r) = self.list.iter_mut().find(|r| r.at == at && r.what == what && r.said && !r.seen) {
            r.seen = true;
            self.save();
        }
    }

    /// Lets it come again more or less often, as a click goes through them.
    /// The time it is on show at, and how often from now on.
    pub fn turn(&mut self, at: i64, what: &str) -> Option<Option<Every>> {
        let i = self.place(at, what).filter(|i| !self.list[*i].said)?;
        let r = &mut self.list[i];
        r.every = Every::after(r.every, r.day());
        let every = r.every;
        self.changed();
        Some(every)
    }

    pub fn remove(&mut self, at: i64, what: &str) {
        if let Some(i) = self.place(at, what) {
            self.list.remove(i);
            self.changed();
        }
    }

    pub fn see(&mut self) {
        if self.unseen() {
            self.list.iter_mut().filter(|r| r.said).for_each(|r| r.seen = true);
            self.save();
        }
    }

    /// Those whose time has come, each only once.
    pub fn take_due(&mut self, now: i64) -> Vec<Reminder> {
        let due: Vec<Reminder> = self.list.iter().filter(|r| !r.said && r.at <= now).cloned().collect();
        self.list = without_old(&self.list, now);
        if !due.is_empty() {
            let again: Vec<Reminder> = due.iter().filter_map(|r| Some(Reminder { at: r.every?.next(r.at, now)?, ..r.clone() })).collect();
            self.list.iter_mut().filter(|r| r.at <= now).for_each(|r| (r.said, r.every) = (true, None));
            again.into_iter().for_each(|r| self.insert(r));
            self.save();
        }
        self.wait();
        due
    }

    fn changed(&mut self) {
        self.save();
        self.wait();
    }

    fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if !self.loaded {
            self.dirty = true;
            return;
        }
        if let Err(e) = kept::save(file, &self.list) {
            log::debug(&format!("keeping the reminders failed: {e}"));
        } else {
            self.dirty = false;
        }
    }

    /// Waits for the next one in the background, and only for that.
    fn wait(&self) {
        let run = WAIT.fetch_add(1, Ordering::Relaxed) + 1;
        let (Some(tx), Some(next)) = (self.tx.clone(), self.next().next()) else { return };
        let at = next.at;
        net::spawn("reminder", move || {
            while WAIT.load(Ordering::Relaxed) == run {
                let left = at - now();
                if left <= 0 {
                    tx.send(AppEvent::ReminderDue);
                    return;
                }
                let t = unsafe { GetLocalTime() };
                let to_minute = Duration::from_millis(crate::taskbar::clock::ms_to_next_minute(t.wSecond, t.wMilliseconds).into());
                std::thread::sleep(to_minute.min(LOOK));
            }
        });
    }
}

impl Drop for Reminders {
    fn drop(&mut self) {
        if self.tx.is_some() {
            WAIT.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn without_old(list: &[Reminder], now: i64) -> Vec<Reminder> {
    let mut out: Vec<Reminder> = list.iter().filter(|r| !r.said || r.at > now - KEEP).cloned().collect();
    out.sort_by_key(|r| r.at);
    out
}

/// "Today, 18:00", "Friday 11 Dec, 18:00".
pub fn when_text(at: i64, now: i64) -> String {
    let (d, today) = (Day::from_number(at.div_euclid(DAY_MIN)), Day::from_number(now.div_euclid(DAY_MIN)));
    let day = match d.number() - today.number() {
        -1..=1 => distance(d, today),
        _ => d.text("dddd d MMM"),
    };
    format!("{day}, {}", crate::taskbar::clock::time_of(at.rem_euclid(DAY_MIN) as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 20_794 * DAY_MIN + 14 * 60;

    fn what(list: &[Reminder]) -> Vec<&str> {
        list.iter().map(|r| r.what.as_str()).collect()
    }

    #[test]
    fn each_is_said_once_even_after_the_app_was_off() {
        let file = kept::test_file("remind-once");
        let mut r = Reminders::load(file.clone(), None);
        r.add("late", NOW + 90, None);
        r.add("soon", NOW + 10, None);
        r.add("same", NOW + 10, None);
        assert_eq!(what(&r.list), ["soon", "same", "late"]);
        assert!(r.take_due(NOW + 9).is_empty() && !r.unseen());
        drop(r);
        let mut r = Reminders::load(file.clone(), None);
        assert_eq!(what(&r.take_due(NOW + 60)), ["soon", "same"]);
        assert!(r.take_due(NOW + 60).is_empty() && r.unseen());
        r.see();
        assert!(!r.unseen());
        assert_eq!(r.next().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["late"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn those_said_go_after_a_week_the_others_never() {
        let old = Reminder { what: "old".into(), at: NOW - KEEP - 1, said: true, seen: true, every: None };
        let missed = Reminder { said: false, what: "missed".into(), ..old.clone() };
        let last = Reminder { at: NOW - KEEP + 1, what: "last".into(), ..old.clone() };
        assert_eq!(what(&without_old(&[last, old, missed], NOW)), ["missed", "last"]);
    }

    #[test]
    fn days_have_their_own() {
        let mut r = Reminders::default();
        r.add("a", NOW + DAY_MIN, None);
        r.add("b", NOW + 5, None);
        assert_eq!(r.on(Day::from_number(20_795)).iter().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["a"]);
        r.remove(NOW + DAY_MIN, "a");
        r.remove(NOW + DAY_MIN, "b");
        assert_eq!(what(&r.list), ["b"]);
    }

    #[test]
    fn one_that_comes_again_is_said_each_time_and_kept_once() {
        let file = kept::test_file("remind-every");
        let mut r = Reminders::load(file.clone(), None);
        r.add("pills", NOW + 10, Some(Every::Days(1)));
        assert_eq!(what(&r.take_due(NOW + 10)), ["pills"]);
        assert!(r.take_due(NOW + 11).is_empty());
        drop(r);
        // The PC is off for three days: said once, and then on.
        let mut r = Reminders::load(file.clone(), None);
        assert_eq!(what(&r.take_due(NOW + 3 * DAY_MIN)), ["pills"]);
        assert_eq!(r.next().map(|r| (r.at, r.every)).collect::<Vec<_>>(), [(NOW + 10 + 3 * DAY_MIN, Some(Every::Days(1)))]);
        // Taking away one that was said leaves those to come, and the other way round.
        r.remove(NOW + 10, "pills");
        assert_eq!(r.next().count(), 1);
        r.remove(NOW + 10 + 5 * DAY_MIN, "pills");
        assert_eq!(r.next().count(), 0, "a later one stands for all of them");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn later_ones_show_on_their_days_but_a_daily_one_marks_only_its_next() {
        let mut r = Reminders::default();
        let day = |n: i64| Day::from_number(20_794 + n);
        r.add("weekly", NOW, Some(Every::Days(7)));
        r.add("daily", NOW + 5, Some(Every::Days(1)));
        assert_eq!(what(&r.on(day(7))), ["weekly", "daily"]);
        assert_eq!(what(&r.on(day(6))), ["daily"]);
        assert!(r.on(day(-1)).is_empty());
        assert_eq!([0, 1, 6, 7, 14].map(|n| r.marks(day(n))), [true, false, false, true, true]);
    }

    #[test]
    fn put_off_it_moves_and_doesnt_double() {
        let mut r = Reminders::default();
        r.add("tea", NOW, Some(Every::Days(1)));
        r.take_due(NOW);
        r.snooze(NOW, "tea", NOW + 10);
        assert!(!r.unseen(), "it has been dealt with");
        assert_eq!(r.list.iter().map(|r| (r.at, r.said, r.every)).collect::<Vec<_>>(), [(NOW + 10, false, None), (NOW + DAY_MIN, false, Some(Every::Days(1)))]);
        assert_eq!(what(&r.take_due(NOW + 10)), ["tea"]);
        r.done(NOW + 10, "tea");
        assert!(!r.unseen() && r.on(Day::from_number(20_794)).len() == 1);
        // Removed in the meantime, it is still said again.
        r.snooze(NOW + 999, "gone", NOW + 60);
        assert_eq!(r.next().next().map(|r| r.what.as_str()), Some("gone"));
    }

    #[test]
    fn a_click_changes_how_often_also_on_a_later_day() {
        let mut r = Reminders::default();
        r.add("tea", NOW, None);
        assert_eq!(r.turn(NOW, "tea"), Some(Some(Every::Days(1))));
        assert!(matches!(r.turn(NOW + 4 * DAY_MIN, "tea"), Some(Some(Every::Week(_)))));
        assert_eq!(r.turn(NOW, "other"), None);
        r.take_due(NOW);
        assert_eq!(r.turn(NOW, "tea"), None, "over");
    }

    #[test]
    fn a_file_from_before_they_could_come_again_is_read() {
        let old: Vec<Reminder> = serde_json::from_str(r#"[{"what":"a","at":5,"said":true,"seen":false}]"#).unwrap();
        assert_eq!(old[0].every, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("every"));
        let new = Reminder { every: Some(Every::Months(1, 31)), ..old[0].clone() };
        assert_eq!(serde_json::from_str::<Reminder>(&serde_json::to_string(&new).unwrap()).unwrap(), new);
    }

    #[test]
    fn near_days_are_called_so() {
        assert!(when_text(NOW + 60, NOW).starts_with("Today, "));
        assert!(when_text(NOW + DAY_MIN, NOW).starts_with("Tomorrow, "));
        assert!(when_text(NOW - DAY_MIN, NOW).starts_with("Yesterday, "));
        assert!(when_text(NOW + 4 * DAY_MIN, NOW).contains("11"));
    }

    #[test]
    fn preload_add_does_not_clobber_disk_and_merges_chronologically_with_dedup() {
        let file = kept::test_file("remind-merge");
        let saved = vec![
            Reminder { what: "earlier".into(), at: NOW + 10, said: false, seen: false, every: None },
            Reminder { what: "dup".into(), at: NOW + 30, said: false, seen: false, every: None },
            Reminder { what: "unseen".into(), at: NOW - 30, said: true, seen: false, every: None },
            Reminder { what: "seen".into(), at: NOW - 60, said: true, seen: true, every: None },
            Reminder { what: "expired".into(), at: NOW - KEEP - 5, said: true, seen: true, every: None },
        ];
        kept::save(&file, &saved).unwrap();

        let mut r = Reminders::pending(file.clone(), None);
        assert!(r.add("new-mid", NOW + 20, None));
        assert!(r.add("dup", NOW + 30, None));
        // Before load finishes, reminders.json on disk must remain untouched.
        assert_eq!(kept::load::<Vec<Reminder>>(&file), saved);

        let disk = without_old(&kept::load::<Vec<Reminder>>(&file), NOW);
        r.merge_loaded(disk, NOW);

        assert_eq!(what(&r.list), ["seen", "unseen", "earlier", "new-mid", "dup"]);
        // Seen/unseen state from loaded reminders is preserved.
        assert!(r.unseen());
        let seen_item = r.list.iter().find(|i| i.what == "seen").unwrap();
        let unseen_item = r.list.iter().find(|i| i.what == "unseen").unwrap();
        assert!(seen_item.said && seen_item.seen);
        assert!(unseen_item.said && !unseen_item.seen);
        // Deferred dirty changes were flushed to disk after merging.
        let persisted: Vec<Reminder> = kept::load(&file);
        assert_eq!(persisted, r.list);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn merge_respects_most_limit_while_preserving_newly_added_reminders() {
        let mut r = Reminders::pending(kept::test_file("remind-cap"), None);
        assert!(r.add("brand-new-1", NOW + 500, None));
        assert!(r.add("brand-new-2", NOW + 600, None));

        let mut loaded = Vec::with_capacity(MOST);
        for i in 0..MOST {
            loaded.push(Reminder {
                what: format!("disk-{i}"),
                at: NOW + 10 + i as i64,
                said: i < 2,
                seen: i < 2,
                every: None,
            });
        }
        r.file = None; // Keep this test purely in-memory.
        r.merge_loaded(loaded, NOW);

        assert_eq!(r.list.len(), MOST);
        assert!(r.list.iter().any(|i| i.what == "brand-new-1"));
        assert!(r.list.iter().any(|i| i.what == "brand-new-2"));
        // Oldest already-said disk items were evicted first to stay within MOST.
        assert!(!r.list.iter().any(|i| i.what == "disk-0"));
        assert!(!r.list.iter().any(|i| i.what == "disk-1"));
        // Chronological order holds across the entire merged list.
        assert!(r.list.windows(2).all(|w| w[0].at <= w[1].at));
    }

    #[test]
    fn overdue_loaded_reminders_fire_once_after_merge() {
        let file = kept::test_file("remind-overdue");
        let saved = vec![
            Reminder { what: "overdue".into(), at: NOW - 5, said: false, seen: false, every: None },
            Reminder { what: "future".into(), at: NOW + 60, said: false, seen: false, every: None },
        ];
        kept::save(&file, &saved).unwrap();

        let mut r = Reminders::pending(file.clone(), None);
        let disk = without_old(&kept::load::<Vec<Reminder>>(&file), NOW);
        r.merge_loaded(disk, NOW);

        let due = r.take_due(NOW);
        assert_eq!(what(&due), ["overdue"]);
        assert!(r.take_due(NOW).is_empty());
        assert!(r.unseen());
        assert_eq!(r.next().map(|i| i.what.as_str()).collect::<Vec<_>>(), ["future"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn early_shutdown_before_load_never_overwrites_saved_reminders() {
        let file = kept::test_file("remind-early-drop");
        let saved = vec![Reminder { what: "keep-me".into(), at: NOW + 45, said: false, seen: false, every: None }];
        kept::save(&file, &saved).unwrap();

        {
            let mut r = Reminders::pending(file.clone(), None);
            assert!(r.add("transient", NOW + 15, None));
            // Drop occurs before merge_loaded ever arrives.
        }
        assert_eq!(kept::load::<Vec<Reminder>>(&file), saved);
        std::fs::remove_file(file).unwrap();
    }
}
