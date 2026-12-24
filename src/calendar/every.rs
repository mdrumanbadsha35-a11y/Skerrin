//! Reminders that come again: every so many days, on some weekdays, every
//! month or every year. (Followed calendars have rules of their own: `repeat`.)

use serde::{Deserialize, Serialize};

use super::dates::{Day, Month};
use super::words::DAY_MIN;
use crate::i18n::{tr, trf};

/// Monday to Friday, and the rest of the week (Monday is the first bit).
pub const WORKDAYS: u8 = 0b001_1111;
pub const WEEKEND: u8 = 0b110_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Every {
    /// So many days after the last.
    Days(u16),
    /// On these weekdays, a bit each.
    Week(u8),
    /// So many months after the last, on this day or the month's last.
    Months(u8, u8),
    /// On this day of this month.
    Year(u8, u8),
}

/// `day` in the month `m`, or its last day where it has fewer.
fn day_in(m: Month, day: u8) -> Day {
    let last = m.moved(1).first().number() - 1;
    Day::from_number((m.first().number() + i64::from(day.max(1)) - 1).min(last))
}

fn months_between(a: Day, b: Day) -> i32 {
    (b.year - a.year) * 12 + i32::from(b.month) - i32::from(a.month)
}

impl Every {
    /// Whether it can be on `d` at all, wherever it begins.
    pub fn fits(self, d: Day) -> bool {
        match self {
            Every::Days(_) => true,
            Every::Week(days) => days >> d.weekday() & 1 == 1,
            Every::Months(_, day) => d == day_in(Month::of(d), day),
            Every::Year(month, day) => d.month == month && d == day_in(Month::of(d), day),
        }
    }

    /// Whether one that is on `first` is also on `d`, later.
    pub fn is_on(self, first: Day, d: Day) -> bool {
        let steps = match self {
            Every::Days(n) => (d.number() - first.number()) % i64::from(n.max(1)) == 0,
            Every::Months(n, _) => months_between(first, d) % i32::from(n.max(1)) == 0,
            Every::Week(_) | Every::Year(..) => true,
        };
        d > first && steps && self.fits(d)
    }

    /// The next time after `at` that is still to come. Those missed while the
    /// PC was off aren't made up for one by one.
    pub fn next(self, at: i64, now: i64) -> Option<i64> {
        let first = Day::from_number(at.div_euclid(DAY_MIN));
        let minute = at.rem_euclid(DAY_MIN);
        let from = first.number().max(now.div_euclid(DAY_MIN) - 1) + 1;
        // 29 February is the rarest, and falls on the 28th in between.
        let days = match self {
            Every::Days(n) => i64::from(n) + 1,
            Every::Week(_) => 8,
            Every::Months(n, _) => (i64::from(n) + 1) * 31,
            Every::Year(..) => 2 * 366,
        };
        (from - 1..=from + days).map(Day::from_number).filter(|d| self.is_on(first, *d)).map(|d| d.number() * DAY_MIN + minute).find(|t| *t > now)
    }

    /// The next one a click chooses, for one on `day`; after the last, none.
    pub fn after(now: Option<Every>, day: Day) -> Option<Every> {
        match now {
            None => Some(Every::Days(1)),
            Some(Every::Days(1)) => Some(Every::Week(1 << day.weekday())),
            Some(Every::Week(_)) => Some(Every::Months(1, day.day)),
            Some(Every::Months(..)) => Some(Every::Year(day.month, day.day)),
            Some(_) => None,
        }
    }

    /// "Every day", "Weekly, Mon, Thu".
    pub fn text(self) -> String {
        // Any week will do for the names: this one began on a Monday.
        let name = |i: u8| Day { year: 2026, month: 12, day: 7 + i }.text("ddd");
        match self {
            Every::Days(1) => tr("Every day").into(),
            Every::Days(7) => tr("Every week").into(),
            Every::Days(n) if n % 7 == 0 => trf("Every {} weeks", &[&(n / 7)]),
            Every::Days(n) => trf("Every {} days", &[&n]),
            Every::Week(WORKDAYS) => tr("Monday to Friday").into(),
            Every::Week(days) => trf("Weekly, {}", &[&(0..7).filter(|i| days >> i & 1 == 1).map(name).collect::<Vec<_>>().join(", ")]),
            Every::Months(1, _) => tr("Every month").into(),
            Every::Months(n, _) => trf("Every {} months", &[&n]),
            Every::Year(..) => tr("Every year").into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u8, day: u8) -> Day {
        Day { year, month, day }
    }

    fn at(day: Day, hour: i64) -> i64 {
        day.number() * DAY_MIN + hour * 60
    }

    /// The next `n` days after each other.
    fn run(e: Every, first: Day, n: usize) -> Vec<(u8, u8)> {
        let mut t = at(first, 9);
        (0..n)
            .map(|_| {
                t = e.next(t, t).unwrap();
                assert_eq!(t.rem_euclid(DAY_MIN), 9 * 60);
                let day = Day::from_number(t.div_euclid(DAY_MIN));
                (day.month, day.day)
            })
            .collect()
    }

    #[test]
    fn each_kind_comes_again_when_it_should() {
        let monday = d(2026, 12, 7);
        assert_eq!(run(Every::Days(1), monday, 2), [(12, 8), (12, 9)]);
        assert_eq!(run(Every::Days(14), monday, 2), [(12, 21), (1, 4)]);
        assert_eq!(run(Every::Week(0b000_1001), monday, 3), [(12, 10), (12, 14), (12, 17)]);
        assert_eq!(run(Every::Week(WORKDAYS), d(2026, 12, 11), 1), [(12, 14)]);
        assert_eq!(run(Every::Months(1, 15), d(2026, 12, 15), 2), [(1, 15), (2, 15)]);
        assert_eq!(run(Every::Months(3, 1), d(2026, 12, 1), 2), [(3, 1), (6, 1)]);
        assert_eq!(run(Every::Year(12, 7), monday, 1), [(12, 7)]);
    }

    #[test]
    fn a_day_a_month_doesnt_have_is_its_last() {
        assert_eq!(run(Every::Months(1, 31), d(2026, 12, 31), 4), [(1, 31), (2, 28), (3, 31), (4, 30)]);
        assert_eq!(run(Every::Year(2, 29), d(2027, 2, 28), 2), [(2, 29), (2, 28)]);
    }

    #[test]
    fn after_a_long_time_off_only_the_next_one_to_come_counts() {
        let start = at(d(2026, 12, 7), 9);
        // Ten days later, at noon.
        assert_eq!(Every::Days(1).next(start, at(d(2026, 12, 17), 12)), Some(at(d(2026, 12, 18), 9)));
        assert_eq!(Every::Days(1).next(start, at(d(2026, 12, 17), 8)), Some(at(d(2026, 12, 17), 9)));
        // Every third day goes on counting from the first.
        assert_eq!(Every::Days(3).next(start, at(d(2026, 12, 17), 12)), Some(at(d(2026, 12, 19), 9)));
        assert_eq!(Every::Year(12, 7).next(start, at(d(2029, 6, 1), 12)), Some(at(d(2029, 12, 7), 9)));
        assert_eq!(Every::Months(5, 7).next(start, at(d(2029, 6, 1), 12)), Some(at(d(2029, 6, 7), 9)));
    }

    #[test]
    fn a_click_goes_through_them_and_back_to_once() {
        let day = d(2026, 12, 10);
        let mut e = None;
        let mut all = Vec::new();
        for _ in 0..5 {
            e = Every::after(e, day);
            all.push(e);
        }
        assert_eq!(all, [Some(Every::Days(1)), Some(Every::Week(0b1000)), Some(Every::Months(1, 10)), Some(Every::Year(12, 10)), None]);
        assert_eq!(Every::after(Some(Every::Days(3)), day), None);
    }

    #[test]
    fn it_says_how_often() {
        let all = [Every::Days(1), Every::Days(3), Every::Days(7), Every::Days(14), Every::Week(WORKDAYS), Every::Months(1, 5), Every::Months(3, 5), Every::Year(1, 1)];
        assert_eq!(all.map(Every::text), ["Every day", "Every 3 days", "Every week", "Every 2 weeks", "Monday to Friday", "Every month", "Every 3 months", "Every year"]);
        let two = Every::Week(0b000_1001).text();
        assert!(two.starts_with("Weekly, ") && two.matches(',').count() == 2, "{two}");
    }
}
