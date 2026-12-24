//! "call mum 6pm" into what and when (pure). Times are minutes of local time
//! since 1970, as the clock on the wall shows them.

use super::dates::{Day, Month};
use super::every::{Every, WEEKEND, WORKDAYS};

pub const DAY_MIN: i64 = 24 * 60;
/// A day without a time means this one (9:00), "tonight" this one (20:00).
const MORNING: i64 = 9 * 60;
const EVENING: i64 = 20 * 60;
/// From this hour on a bare "7" or "at 7" on another day is in the morning.
const DAY_STARTS: u32 = 7;
/// The furthest "in 3 hours", "in 2 weeks" can be.
const MOST_IN: i64 = 100_000;

/// Words that belong to the time after them.
const LINKS: [&str; 8] = ["at", "@", "on", "by", "next", "this", "around", "from"];
const LEADS: [&str; 3] = ["remind me to ", "remind me ", "reminder "];

const WEEKDAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

/// Why there is no reminder in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    NoTime,
    Past,
}

/// A time as it was written.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Clock {
    minute: i64,
    /// Could be in the morning or in the evening.
    either: bool,
}

/// The words, and which of them are about the time.
struct Words<'a> {
    all: Vec<&'a str>,
    low: Vec<String>,
    used: Vec<bool>,
}

impl<'a> Words<'a> {
    fn new(text: &'a str) -> Self {
        let all: Vec<&str> = text.split_whitespace().collect();
        let low: Vec<String> = all.iter().map(|w| w.trim_end_matches([',', ';', '!', '?', '.']).to_lowercase()).collect();
        Words { used: vec![false; all.len()], all, low }
    }

    fn at(&self, i: usize) -> &str {
        self.low.get(i).map_or("", String::as_str)
    }

    fn before(&self, i: usize) -> &str {
        i.checked_sub(1).map_or("", |b| self.at(b))
    }

    /// Takes `n` words from `i` on, and what leads up to them.
    fn take(&mut self, i: usize, n: usize) {
        self.used[i..i + n].fill(true);
        let mut b = i;
        while b > 0 && !self.used[b - 1] && LINKS.contains(&self.before(b)) {
            b -= 1;
            self.used[b] = true;
        }
    }

    fn rest(&self) -> String {
        let left: Vec<&str> = self.all.iter().zip(&self.used).filter(|(_, u)| !**u).map(|(w, _)| *w).collect();
        left.join(" ")
    }
}

/// "6", "6:30", "6.30" as hour and minute.
fn hour_minute(s: &str) -> Option<(u32, u32)> {
    let digits = |s: &str, most: usize| (!s.is_empty() && s.len() <= most && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten();
    match s.split_once([':', '.']) {
        Some((h, m)) if m.len() == 2 => Some((digits(h, 2)?, digits(m, 2).filter(|m| *m < 60)?)),
        Some(_) => None,
        None => Some((digits(s, 2)?, 0)),
    }
}

/// With "am" or "pm" after it.
fn with_half(s: &str, half: &str) -> Option<Clock> {
    let late = match half {
        "am" | "a.m" => 0,
        "pm" | "p.m" => 12,
        _ => return None,
    };
    let (h, m) = hour_minute(s).filter(|(h, _)| (1..=12).contains(h))?;
    Some(Clock { minute: i64::from((h % 12 + late) * 60 + m), either: false })
}

/// `s` is a time by itself; `led`: after "at", where less will do.
fn clock(s: &str, led: bool) -> Option<Clock> {
    match s {
        "noon" => return Some(Clock { minute: 12 * 60, either: false }),
        "midnight" => return Some(Clock { minute: DAY_MIN, either: false }),
        _ => {}
    }
    if let Some(c) = ["am", "pm", "a.m", "p.m"].iter().find_map(|half| with_half(s.strip_suffix(half)?, half)) {
        return Some(c);
    }
    if !led && !s.contains(':') {
        return None;
    }
    let (h, m) = hour_minute(s).filter(|(h, _)| *h < 24)?;
    Some(Clock { minute: i64::from(h * 60 + m), either: (1..12).contains(&h) && !s.starts_with('0') })
}

/// The time in the words; the last one counts.
fn find_clock(w: &mut Words) -> Option<(usize, Clock)> {
    for i in (0..w.low.len()).rev().filter(|i| !w.used[*i]).collect::<Vec<_>>() {
        if let Some(c) = with_half(w.at(i).trim_start_matches('@'), w.at(i + 1)) {
            w.take(i, 2);
            return Some((i, c));
        }
        if let Some(c) = clock(w.at(i).trim_start_matches('@'), w.at(i).starts_with('@')) {
            w.take(i, 1);
            return Some((i, c));
        }
    }
    // "at 6", unless more follows it ("at 5 Park Street").
    for i in (1..w.low.len()).rev() {
        let ends = i + 1 == w.low.len() || w.used[i + 1];
        if ends && !w.used[i] && matches!(w.before(i), "at" | "@") {
            if let Some(c) = clock(w.at(i), true) {
                w.take(i, 1);
                return Some((i, c));
            }
        }
    }
    None
}

/// How far ahead it is.
#[derive(Clone, Copy)]
enum Ahead {
    Minutes(i64),
    /// Counted by the calendar: "in 1 day" is in the morning, "in 24 hours" now.
    Days(i64),
}

/// "in 10 minutes", "in 2h", "in half an hour", "in 3 days".
fn find_in(w: &mut Words) -> Option<Ahead> {
    for i in 0..w.low.len().saturating_sub(1) {
        if w.at(i) != "in" {
            continue;
        }
        if w.at(i + 1) == "half" && w.at(i + 2) == "an" && w.at(i + 3) == "hour" {
            w.take(i, 4);
            return Some(Ahead::Minutes(30));
        }
        let (number, unit) = w.at(i + 1).split_at(w.at(i + 1).find(|c: char| !c.is_ascii_digit()).unwrap_or(w.at(i + 1).len()));
        let (n, unit, words) = match (number, unit) {
            ("", "a" | "an" | "one") => (1, w.at(i + 2), 3),
            ("", _) => continue,
            (n, "") => (n.parse().unwrap_or(0), w.at(i + 2), 3),
            (n, unit) => (n.parse().unwrap_or(0), unit, 2),
        };
        let each = match unit {
            "m" | "min" | "mins" | "minute" | "minutes" => Ahead::Minutes(1),
            "h" | "hr" | "hrs" | "hour" | "hours" => Ahead::Minutes(60),
            "d" | "day" | "days" => Ahead::Days(1),
            "week" | "weeks" => Ahead::Days(7),
            _ => continue,
        };
        if (1..=MOST_IN).contains(&n) {
            w.take(i, words);
            return Some(match each {
                Ahead::Minutes(m) => Ahead::Minutes(n * m),
                Ahead::Days(d) => Ahead::Days(n * d),
            });
        }
    }
    None
}

/// How often, and the day it is about when it says so.
struct Often {
    every: Every,
    /// "every evening", "every night".
    evening: bool,
    /// It names its day itself; else it is the first one's.
    dated: bool,
}

/// "every day", "every mon and thu", "every 2 weeks", "every month on the 1st".
fn find_every(w: &mut Words) -> Option<Often> {
    let i = (0..w.low.len()).find(|i| !w.used[*i] && matches!(w.at(*i), "every" | "each"))?;
    let often = |every| Some(Often { every, evening: false, dated: false });
    // "every 2 days", "every other week"
    let (n, u) = match w.at(i + 1) {
        "other" | "second" | "2nd" => (2, i + 2),
        s => s.parse::<u16>().map_or((1, i + 1), |n| (n, i + 2)),
    };
    if !(1..=99).contains(&n) {
        return None;
    }
    let unit = w.at(u).to_string();
    let found = match unit.as_str() {
        "day" | "days" => often(Every::Days(n)),
        "week" | "weeks" => often(Every::Days(7 * n)),
        "month" | "months" => often(Every::Months(n as u8, 0)),
        "year" if n == 1 => often(Every::Year(0, 0)),
        "morning" if n == 1 => often(Every::Days(1)),
        "evening" | "night" if n == 1 => often(Every::Days(1)).map(|o| Often { evening: true, ..o }),
        "weekday" | "weekdays" | "workday" | "workdays" if n == 1 => often(Every::Week(WORKDAYS)),
        "weekend" | "weekends" if n == 1 => often(Every::Week(WEEKEND)),
        _ => None,
    };
    if let Some(mut o) = found {
        w.take(i, u + 1 - i);
        if let Every::Months(n, _) = o.every {
            if let Some(day) = day_of_month(w, i, u + 1) {
                o = Often { every: Every::Months(n, day), dated: true, ..o };
            }
        }
        return Some(o);
    }
    if u != i + 1 {
        return None;
    }
    // "every mon, wed and fri": as far as the names go.
    let weekday = |s: &str| named(&WEEKDAYS, s).or_else(|| named(&WEEKDAYS, s.strip_suffix('s')?));
    let (mut days, mut end) = (0u8, u);
    for k in u..w.low.len() {
        match weekday(w.at(k)) {
            Some(d) => (days, end) = (days | 1 << d, k + 1),
            None if days != 0 && matches!(w.at(k), "and" | "&" | "or" | "+") => {}
            None => break,
        }
    }
    if days != 0 {
        w.take(i, end - i);
        return Some(Often { every: Every::Week(days), evening: false, dated: true });
    }
    // "every 12 december": the date itself is read as any other.
    let date = [(u, u + 1), (u + 1, u)].into_iter().any(|(m, d)| named(&MONTHS, w.at(m)).is_some() && day_number(w.at(d)).is_some());
    if date {
        w.used[i] = true;
        return often(Every::Year(0, 0));
    }
    None
}

/// "on the 5th" after it, or "the 5th of" before.
fn day_of_month(w: &mut Words, from: usize, to: usize) -> Option<u8> {
    let mut k = to;
    while matches!(w.at(k), "on" | "the") {
        k += 1;
    }
    if k > to && let Some(d) = day_number(w.at(k)) {
        w.take(to, k + 1 - to);
        return Some(d);
    }
    let d = from.checked_sub(2).filter(|_| w.before(from) == "of").and_then(|k| day_number(w.at(k)))?;
    w.take(from - 2, 2);
    if from >= 3 && w.at(from - 3) == "the" {
        w.take(from - 3, 1);
    }
    Some(d)
}

/// The place in `names` of `s`, written out or as its first letters.
fn named(names: &[&str], s: &str) -> Option<usize> {
    names.iter().position(|n| *n == s || (s.len() >= 3 && s.len() <= 4 && n.starts_with(s)))
}

/// 1..=31 out of "12", "12th", "3rd".
fn day_number(s: &str) -> Option<u8> {
    let digits = ["st", "nd", "rd", "th"].iter().find_map(|e| s.strip_suffix(e)).unwrap_or(s);
    digits.parse().ok().filter(|d| digits.len() <= 2 && (1..=31).contains(d))
}

/// The next `day`.`month` that isn't over.
fn next_date(month: u8, day: u8, today: Day) -> Option<Day> {
    let there = |d: &Day| Month::of(Day::from_number(d.number())) == Month::of(*d);
    (0..=8).map(|y| Day { year: today.year + y, month, day }).find(|d| there(d) && *d >= today)
}

/// A day in the words. `time`: where the time was found; short names of
/// weekdays count only next to it ("fri 3pm", not "sun cream").
fn find_day(w: &mut Words, time: Option<usize>, today: Day) -> Option<(Day, bool)> {
    for i in 0..w.low.len() {
        if w.used[i] {
            continue;
        }
        let ahead = match w.at(i) {
            "today" => Some((0, false)),
            "tonight" => Some((0, true)),
            "tomorrow" | "tmrw" | "tmr" => Some((1, false)),
            _ => None,
        };
        if let Some((n, tonight)) = ahead {
            w.take(i, 1);
            return Some((Day::from_number(today.number() + n), tonight));
        }
        let by_time = time.is_some_and(|_| (i > 0 && w.used[i - 1]) || w.used.get(i + 1) == Some(&true));
        let led = matches!(w.before(i), "on" | "next" | "this" | "by");
        if let Some(n) = named(&WEEKDAYS, w.at(i)).filter(|n| WEEKDAYS[*n] == w.at(i) || by_time || led) {
            let on = (n as i64 - i64::from(today.weekday())).rem_euclid(7);
            w.take(i, 1);
            // "Next" and a day is never today.
            return Some((Day::from_number(today.number() + if on == 0 { 7 } else { on }), false));
        }
        for (m, d) in [(i, i + 1), (i + 1, i)] {
            let free = !w.used.get(m).is_none_or(|u| *u) && !w.used.get(d).is_none_or(|u| *u);
            if let (true, Some(month), Some(day)) = (free, named(&MONTHS, w.at(m)), day_number(w.at(d))) {
                let date = next_date(month as u8 + 1, day, today)?;
                w.take(i, 2);
                return Some((date, false));
            }
        }
    }
    None
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// What to say, when, and how often: "every …" is understood too.
pub fn read_every(text: &str, picked: Day, now: i64) -> Result<(String, i64, Option<Every>), Why> {
    let mut w = words_of(text);
    let Some(o) = find_every(&mut w) else { return read(text, picked, now).map(|(what, at)| (what, at, None)) };
    let today = Day::from_number(now.div_euclid(DAY_MIN));
    let time = find_clock(&mut w);
    let named = if o.dated { None } else { find_day(&mut w, time.map(|t| t.0), today) };
    let start = named.map_or(picked.max(today), |n| n.0);
    let every = match o.every {
        Every::Months(n, 0) => Every::Months(n, start.day),
        Every::Year(..) => Every::Year(start.month, start.day),
        e => e,
    };
    let evening = o.evening || named.is_some_and(|n| n.1);
    // "at 9" is the same every time, whatever the time is now.
    let late = |t: Clock| t.either && (evening || t.minute < i64::from(DAY_STARTS) * 60);
    let minute = time.map_or(if evening { EVENING } else { MORNING }, |t| t.1.minute + if late(t.1) { DAY_MIN / 2 } else { 0 });
    let clock = Clock { minute, either: false };
    // The first day it can be, and whose time isn't over.
    let days = (start.number()..=start.number() + 2 * 366).map(Day::from_number).filter(|d| every.fits(*d));
    let at = days.filter_map(|d| when(Some(clock), Some((d, evening)), d, today, now).ok()).next().ok_or(Why::NoTime)?;
    Ok((what_of(&w), at, Some(every)))
}

fn words_of(text: &str) -> Words<'_> {
    let low = text.trim_start().to_lowercase();
    let text = LEADS.iter().find(|l| low.starts_with(**l)).and_then(|l| text.trim_start().get(l.len()..)).unwrap_or(text);
    Words::new(text)
}

fn what_of(w: &Words) -> String {
    let what = capital(w.rest().trim_end_matches([',', ';', '-', ' ']));
    if what.is_empty() { crate::i18n::tr("Reminder").into() } else { what }
}

/// What to say, and when. `picked` is the day on show, for text that names none.
pub fn read(text: &str, picked: Day, now: i64) -> Result<(String, i64), Why> {
    let mut w = words_of(text);
    let today = Day::from_number(now.div_euclid(DAY_MIN));
    let ahead = find_in(&mut w);
    let at = match ahead {
        Some(Ahead::Minutes(m)) => now + m,
        _ => {
            let time = find_clock(&mut w);
            let named = match ahead {
                Some(Ahead::Days(d)) => Some((Day::from_number(today.number() + d), false)),
                _ => find_day(&mut w, time.map(|t| t.0), today),
            };
            when(time.map(|t| t.1), named, picked.max(today), today, now)?
        }
    };
    Ok((what_of(&w), at))
}

fn when(time: Option<Clock>, named: Option<(Day, bool)>, picked: Day, today: Day, now: i64) -> Result<i64, Why> {
    let (day, tonight) = named.unwrap_or((picked, false));
    let start = day.number() * DAY_MIN;
    let Some(t) = time else {
        let at = start + if tonight { EVENING } else { MORNING };
        return if (named.is_some() || day > today) && at > now { Ok(at) } else { Err(Why::NoTime) };
    };
    let half = DAY_MIN / 2;
    let later = |d: i64| d + if t.either && t.minute < i64::from(DAY_STARTS) * 60 { t.minute + half } else { t.minute };
    if t.either && (tonight || day == today) {
        let both = [start + t.minute, start + t.minute + half];
        if let Some(at) = both.into_iter().skip(usize::from(tonight)).find(|at| *at > now) {
            return Ok(at);
        }
    } else if later(start) > now {
        return Ok(later(start));
    }
    // Over for today, and nobody said today: tomorrow.
    if named.is_none() { Ok(later(start + DAY_MIN)) } else { Err(Why::Past) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Monday, 14:05.
    const TODAY: Day = Day { year: 2026, month: 12, day: 7 };

    fn now() -> i64 {
        TODAY.number() * DAY_MIN + 14 * 60 + 5
    }

    /// What, days from today, and the time.
    fn got(text: &str) -> (String, i64, String) {
        on(text, TODAY)
    }

    fn on(text: &str, picked: Day) -> (String, i64, String) {
        let (what, at) = read(text, picked, now()).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        let m = at.rem_euclid(DAY_MIN);
        (what, at.div_euclid(DAY_MIN) - TODAY.number(), format!("{}:{:02}", m / 60, m % 60))
    }

    fn is(what: &str, days: i64, time: &str) -> (String, i64, String) {
        (what.into(), days, time.into())
    }

    #[test]
    fn hours_count_from_now_and_days_by_the_calendar() {
        assert_eq!(got("call mum in 24 hours"), is("Call mum", 1, "14:05"));
        assert_eq!(got("call mum in 48h"), is("Call mum", 2, "14:05"));
        assert_eq!(got("call mum in 1440 minutes"), is("Call mum", 1, "14:05"));
        assert_eq!(got("call mum in 1 day"), is("Call mum", 1, "9:00"));
        assert_eq!(got("call mum in 2 days at 18:30"), is("Call mum", 2, "18:30"));
    }

    #[test]
    fn a_time_anywhere_in_the_words() {
        assert_eq!(got("call mum 6pm"), is("Call mum", 0, "18:00"));
        assert_eq!(got("6:30 pm call mum"), is("Call mum", 0, "18:30"));
        assert_eq!(got("remind me to call Mum at 18:30"), is("Call Mum", 0, "18:30"));
        assert_eq!(got("Take the cake out @5"), is("Take the cake out", 0, "17:00"));
        assert_eq!(got("lunch 12pm"), is("Lunch", 1, "12:00"));
        assert_eq!(got("new year midnight"), is("New year", 1, "0:00"));
        assert_eq!(got("pills, 8.15 p.m."), is("Pills", 0, "20:15"));
        assert_eq!(got("6pm"), is("Reminder", 0, "18:00"));
    }

    #[test]
    fn a_time_that_is_over_means_tomorrow_unless_today_was_said() {
        assert_eq!(got("stretch 9am"), is("Stretch", 1, "9:00"));
        assert_eq!(read("stretch today 9am", TODAY, now()), Err(Why::Past));
    }

    #[test]
    fn without_am_or_pm_the_next_one_is_meant() {
        assert_eq!(got("tea at 3"), is("Tea", 0, "15:00"));
        assert_eq!(got("tea at 1"), is("Tea", 1, "13:00"));
        assert_eq!(got("tea at 2:30"), is("Tea", 0, "14:30"));
        assert_eq!(got("run tomorrow at 8"), is("Run", 1, "8:00"));
        assert_eq!(got("dinner tomorrow at 6"), is("Dinner", 1, "18:00"));
        assert_eq!(got("run tomorrow 06:30"), is("Run", 1, "6:30"));
        assert_eq!(got("film tonight at 9"), is("Film", 0, "21:00"));
    }

    #[test]
    fn days_by_name_and_by_date() {
        assert_eq!(got("dentist tomorrow 10am"), is("Dentist", 1, "10:00"));
        assert_eq!(got("dentist on friday at 10"), is("Dentist", 4, "10:00"));
        assert_eq!(got("meeting fri 3pm"), is("Meeting", 4, "15:00"));
        assert_eq!(got("3pm wed meeting"), is("Meeting", 2, "15:00"));
        assert_eq!(got("bins next monday"), is("Bins", 7, "9:00"));
        assert_eq!(got("Mira's birthday 12 dec"), is("Mira's birthday", 5, "9:00"));
        assert_eq!(got("Mira's birthday Jan 3rd 8pm"), is("Mira's birthday", 27, "20:00"));
        assert_eq!(got("feed the cat tonight"), is("Feed the cat", 0, "20:00"));
        assert_eq!(read("taxes feb 31 9am", TODAY, now()).map(|r| r.1.div_euclid(DAY_MIN) - TODAY.number()), Ok(1));
    }

    #[test]
    fn so_long_from_now() {
        assert_eq!(got("tea in 10 minutes"), is("Tea", 0, "14:15"));
        assert_eq!(got("in 2h call back"), is("Call back", 0, "16:05"));
        assert_eq!(got("walk in half an hour"), is("Walk", 0, "14:35"));
        assert_eq!(got("walk in an hour"), is("Walk", 0, "15:05"));
        assert_eq!(got("renew in 3 days at 5pm"), is("Renew", 3, "17:00"));
        assert_eq!(got("look in the attic 5pm"), is("Look in the attic", 0, "17:00"));
    }

    #[test]
    fn the_picked_day_counts_when_none_is_named() {
        let friday = Day { day: 11, ..TODAY };
        assert_eq!(on("call mum 6pm", friday), is("Call mum", 4, "18:00"));
        assert_eq!(on("call mum", friday), is("Call mum", 4, "9:00"));
        assert_eq!(on("call mum tomorrow 6pm", friday), is("Call mum", 1, "18:00"));
        // A day that is over is no day for a reminder.
        assert_eq!(on("call mum 6pm", Day { day: 1, ..TODAY }), is("Call mum", 0, "18:00"));
    }

    #[test]
    fn ordinary_words_and_numbers_stay_words() {
        assert_eq!(got("buy sun cream 6pm"), is("Buy sun cream", 0, "18:00"));
        assert_eq!(got("pay 6.30 for 2 tickets at 5pm"), is("Pay 6.30 for 2 tickets", 0, "17:00"));
        assert_eq!(got("meet at 5 Park Street 6pm"), is("Meet at 5 Park Street", 0, "18:00"));
        assert_eq!(got("মাকে ফোন 6pm"), is("মাকে ফোন", 0, "18:00"));
    }

    #[test]
    fn every_so_often_is_understood() {
        let friday = Day { day: 11, ..TODAY };
        let often = |text: &str, picked: Day| {
            let (what, at, every) = read_every(text, picked, now()).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            let m = at.rem_euclid(DAY_MIN);
            (what, at.div_euclid(DAY_MIN) - TODAY.number(), format!("{}:{:02}", m / 60, m % 60), every)
        };
        let is = |text: &str, what: &str, days: i64, time: &str, every: Every| assert_eq!(often(text, TODAY), (what.into(), days, time.into(), Some(every)), "{text}");
        is("take pills every day 8am", "Take pills", 1, "8:00", Every::Days(1));
        is("every day at 18:30 stretch", "Stretch", 0, "18:30", Every::Days(1));
        is("stretch every evening", "Stretch", 0, "20:00", Every::Days(1));
        is("water the plants every 3 days", "Water the plants", 1, "9:00", Every::Days(3));
        is("bins every other week 7pm", "Bins", 0, "19:00", Every::Days(14));
        is("stand-up every weekday 9:30", "Stand-up", 1, "9:30", Every::Week(WORKDAYS));
        is("gym every mon and thu 18:00", "Gym", 0, "18:00", Every::Week(0b1001));
        is("gym every tuesday, friday and sunday at 6", "Gym", 1, "18:00", Every::Week(0b101_0010));
        is("stretch every evening at 8", "Stretch", 0, "20:00", Every::Days(1));
        // Monday, and nine is over: the next one.
        is("report every monday 9am", "Report", 7, "9:00", Every::Week(1));
        is("rent every month on the 1st", "Rent", 25, "9:00", Every::Months(1, 1));
        is("rent on the 15th of every month 10am", "Rent", 8, "10:00", Every::Months(1, 15));
        is("filter every 3 months", "Filter", 31, "9:00", Every::Months(3, 7));
        is("Mira's birthday 12 dec every year", "Mira's birthday", 5, "9:00", Every::Year(12, 12));
        is("Mira's birthday every december 12 8pm", "Mira's birthday", 5, "20:00", Every::Year(12, 12));
        assert_eq!(often("call mum every week 6pm", friday), ("Call mum".into(), 4, "18:00".into(), Some(Every::Days(7))));
    }

    #[test]
    fn every_as_an_ordinary_word_stays_one() {
        let plain = |text: &str| read_every(text, TODAY, now()).map(|r| (r.0, r.2));
        assert_eq!(plain("check every door 6pm"), Ok(("Check every door".into(), None)));
        assert_eq!(plain("drink every 2 hours 6pm"), Ok(("Drink every 2 hours".into(), None)));
        assert_eq!(plain("call mum 6pm"), Ok(("Call mum".into(), None)));
        assert_eq!(plain("check every door"), Err(Why::NoTime));
        // Tasks don't come again: there the word is left as it is.
        assert_eq!(got("rent every month 6pm").0, "Rent every month");
    }

    #[test]
    fn without_a_time_there_is_none() {
        for t in ["", "call mum", "call mum today", "call 12 people", "at", "in", "25:00", "13pm", "in 0 minutes", "ß 6", "@"] {
            assert_eq!(read(t, TODAY, now()), Err(Why::NoTime), "{t}");
        }
    }
}
