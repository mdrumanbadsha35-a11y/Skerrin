//! The notifications Windows currently holds, grouped by who sent them.

use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq)]
pub struct NotifItem {
    pub id: u32,
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at_ms: i64,
}

/// Numbers of our own entries. Windows counts its up from one, and calls in a
/// window have the highest.
const OURS: u32 = 1 << 30;

impl NotifItem {
    /// An entry of our own, of which Windows knows nothing.
    pub fn is_ours(&self) -> bool {
        is_ours(self.id)
    }
}

pub fn is_ours(id: u32) -> bool {
    id >> 30 == 1
}

/// The number of our `n`th entry.
pub fn our_id(n: u32) -> u32 {
    OURS | (n & (OURS - 1))
}

#[derive(Default)]
pub struct NotifStore {
    pub items: Vec<NotifItem>,
}

impl NotifStore {
    /// Adds or refreshes an item; true when Windows had not shown it before.
    pub fn upsert(&mut self, n: NotifItem) -> bool {
        match self.items.iter_mut().find(|i| i.id == n.id) {
            Some(i) => {
                *i = n;
                false
            }
            None => {
                self.items.push(n);
                true
            }
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.items.retain(|i| i.id != id);
    }

    /// Empties the list, returning the ids that were in it.
    pub fn clear(&mut self) -> Vec<u32> {
        self.items.drain(..).map(|i| i.id).collect()
    }

    /// Those of one sender (an app and the title it gave) together, newest
    /// first, and the senders by their newest.
    pub fn by_sender(&self) -> Vec<Vec<&NotifItem>> {
        let mut sorted: Vec<&NotifItem> = self.items.iter().collect();
        sorted.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then(b.id.cmp(&a.id)));
        let mut out: Vec<Vec<&NotifItem>> = Vec::new();
        for i in sorted {
            match out.iter_mut().find(|v| v[0].aumid == i.aumid && v[0].title == i.title) {
                Some(v) => v.push(i),
                None => out.push(vec![i]),
            }
        }
        out
    }

    /// Drops items Windows no longer has (dismissed elsewhere).
    pub fn sync(&mut self, current_ids: &HashSet<u32>) {
        self.items.retain(|i| current_ids.contains(&i.id));
    }
}

/// The muted list with `app` added (unless it is already there).
pub fn muted_with(muted: &[String], app: &str) -> Vec<String> {
    let mut out = muted.to_vec();
    if !is_muted(app, muted) {
        out.push(app.to_string());
    }
    out
}

/// The muted list without `app`.
pub fn muted_without(muted: &[String], app: &str) -> Vec<String> {
    muted.iter().filter(|m| !m.eq_ignore_ascii_case(app)).cloned().collect()
}

/// Whether notifications from `app` are muted (exact name, any case).
pub fn is_muted(app: &str, muted: &[String]) -> bool {
    muted.iter().any(|m| m.eq_ignore_ascii_case(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, app: &str, at: i64) -> NotifItem {
        NotifItem { id, aumid: format!("{app}.id"), app: app.into(), title: format!("t{id}"), body: String::new(), at_ms: at }
    }

    #[test]
    fn upsert_reports_new_only_once() {
        let mut s = NotifStore::default();
        assert!(s.upsert(n(1, "Mail", 10)));
        assert!(!s.upsert(n(1, "Mail", 10)));
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn one_senders_are_together_and_the_newest_come_first() {
        let mut s = NotifStore::default();
        let from = |id, app: &str, who: &str, at| NotifItem { title: who.into(), ..n(id, app, at) };
        for x in [from(1, "Chat", "Anna", 10), from(2, "Mail", "Anna", 30), from(3, "Chat", "Anna", 20), from(4, "Chat", "Mira", 15)] {
            s.upsert(x);
        }
        let ids: Vec<Vec<u32>> = s.by_sender().iter().map(|v| v.iter().map(|i| i.id).collect()).collect();
        assert_eq!(ids, [vec![2], vec![3, 1], vec![4]], "the same name in another app is somebody else");
    }

    #[test]
    fn sync_drops_missing() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Mail", 20));
        s.sync(&HashSet::from([2]));
        assert_eq!(s.items.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn clear_returns_every_id() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Chat", 20));
        let mut ids = s.clear();
        ids.sort();
        assert_eq!(ids, [1, 2]);
        assert!(s.items.is_empty());
    }

    #[test]
    fn muting_adds_an_app_once() {
        let m = muted_with(&["Mail".to_string()], "mail");
        assert_eq!(m, ["Mail"]);
        assert_eq!(muted_with(&m, "Teams"), ["Mail", "Teams"]);
        assert_eq!(muted_without(&["Mail".to_string(), "Teams".into()], "MAIL"), ["Teams"]);
    }

    #[test]
    fn muted_match_is_case_insensitive() {
        let muted = ["WhatsApp".to_string()];
        assert!(is_muted("whatsapp", &muted));
        assert!(!is_muted("WhatsApp Beta", &muted));
    }
}
