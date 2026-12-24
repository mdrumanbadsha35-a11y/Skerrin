//! How well a name answers what is typed, and which of its letters do (pure).
//!
//! Accents don't matter, words may come in any order, the first letters of
//! several words are enough, and a slip of the finger is forgiven.

use std::ops::Range;

use windows::Win32::Globalization::{FoldStringW, MAP_COMPOSITE};

/// Small letters without their accents: "Écran" is "ecran".
pub fn fold(s: &str) -> String {
    let low = s.to_lowercase();
    if low.is_ascii() {
        return low;
    }
    let wide: Vec<u16> = low.encode_utf16().collect();
    let mut apart = vec![0u16; wide.len() * 4 + 8];
    // Every letter apart from its marks.
    let n = unsafe { FoldStringW(MAP_COMPOSITE, &wide, Some(&mut apart)) };
    let text = if n > 0 { String::from_utf16_lossy(&apart[..n as usize]) } else { low };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{300}'..='\u{36f}' => {}
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' => out.push('d'),
            'ı' => out.push('i'),
            _ => out.push(c),
        }
    }
    out
}

/// What is typed, made ready once for many names.
pub struct Query {
    whole: String,
    words: Vec<String>,
    /// Without its spaces: "one note" is "OneNote".
    joined: String,
}

impl Query {
    pub fn new(text: &str) -> Query {
        let whole = fold(text.trim());
        let words: Vec<String> = whole.split_whitespace().map(str::to_string).collect();
        let joined = words.concat();
        Query { whole, words, joined }
    }
}

/// From here on, a name answers only if a slip is forgiven.
pub const SLIPPED: u32 = 60;

/// How well `name` answers `query`, lower being better; `None`: not at all.
pub fn score(name: &str, query: &str) -> Option<u32> {
    score_for(name, &Query::new(query))
}

pub fn score_for(name: &str, q: &Query) -> Option<u32> {
    if q.whole.is_empty() {
        return None;
    }
    let plain = fold(name);
    if plain == q.whole {
        return Some(0);
    }
    if plain.starts_with(&q.whole) {
        return Some(10);
    }
    let words: Vec<&str> = plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if q.words.iter().all(|a| words.iter().any(|w| w.starts_with(a.as_str()))) {
        return Some(20);
    }
    let long = q.joined.chars().count();
    if long > 1 && (initials(name).starts_with(&q.joined) || words.iter().filter_map(|w| w.chars().next()).collect::<String>().starts_with(&q.joined)) {
        return Some(30);
    }
    // One or two letters inside a word match nearly everything.
    if long <= 2 {
        return None;
    }
    if words.concat().starts_with(&q.joined) {
        return Some(32);
    }
    if q.words.iter().all(|a| plain.contains(a.as_str())) {
        return Some(50);
    }
    let slips: Option<u32> = q.words.iter().map(|a| words.iter().filter_map(|w| slip(a, w)).min()).sum();
    slips.map(|n| SLIPPED + 4 * n)
}

/// The first letters of a name's words, and of the parts written together in
/// it: "PowerPoint" is "pp".
fn initials(name: &str) -> String {
    let mut before = ' ';
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() && (!before.is_alphanumeric() || (c.is_uppercase() && before.is_lowercase()) || (c.is_ascii_digit() && !before.is_ascii_digit())) {
            out.push(c);
        }
        before = c;
    }
    fold(&out)
}

/// How many slips `typed` is away from the start of `word`: a letter wrong, left
/// out, too many, or two the wrong way round. None: too many of them.
fn slip(typed: &str, word: &str) -> Option<u32> {
    if word.starts_with(typed) {
        return Some(0);
    }
    let (a, b): (Vec<char>, Vec<char>) = (typed.chars().collect(), word.chars().collect());
    let most = match a.len() {
        0..=3 => return None,
        4..=7 => 1,
        _ => 2,
    };
    // Nobody misses the first letter and still means the word, unless the first
    // two are the wrong way round.
    if a[0] != b[0] && !(b.len() > 1 && a[0] == b[1] && a[1] == b[0]) {
        return None;
    }
    let b = &b[..b.len().min(a.len() + most)];
    let mut rows = vec![(0..=b.len()).collect::<Vec<usize>>()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let same = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (rows[i - 1][j] + 1).min(row[j - 1] + 1).min(rows[i - 1][j - 1] + same);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[i - 2][j - 2] + 1);
            }
            row.push(d);
        }
        rows.push(row);
    }
    // The end of the word may still be to come.
    let least = rows[a.len()].iter().copied().min()?;
    (least <= most).then_some(least as u32)
}

/// The parts of `name` that answer `query`, as places in UTF-16, to be shown
/// bold. None found: nothing is marked.
pub fn marks(name: &str, query: &str) -> Vec<Range<u32>> {
    let q = Query::new(query);
    // Letter by letter, so the places stay right when folding makes two of one.
    let mut letters: Vec<(String, u32, u32)> = Vec::new();
    let mut at = 0;
    for c in name.chars() {
        let n = c.len_utf16() as u32;
        letters.push((fold(&c.to_string()), at, at + n));
        at += n;
    }
    let starts = |i: usize, what: &str| -> Option<usize> {
        let mut left = what;
        let mut k = i;
        while !left.is_empty() {
            let (l, ..) = letters.get(k)?;
            left = if let Some(rest) = left.strip_prefix(l.as_str()) { rest } else { return None };
            k += 1;
        }
        Some(k)
    };
    let word_start = |i: usize| i == 0 || !name.chars().nth(i - 1).is_some_and(char::is_alphanumeric);
    let find = |what: &str| {
        let at = |i: usize| starts(i, what).map(|k| letters[i].1..letters[k - 1].2);
        let all = 0..letters.len();
        all.clone().filter(|i| word_start(*i)).find_map(at).or_else(|| all.clone().find_map(at))
    };
    if q.whole.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Range<u32>> = match find(&q.whole) {
        Some(r) => vec![r],
        None => q.words.iter().filter_map(|w| find(w)).collect(),
    };
    out.sort_by_key(|r| r.start);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_and_capitals_make_no_difference() {
        assert_eq!(fold("Écran Größe Łódź Đà"), "ecran grosse lodz da");
        assert_eq!(score("Éditeur", "editeur"), Some(0));
        assert_eq!(score("Rechner", "réch"), Some(10));
        assert_eq!(fold("ক্যালেন্ডার"), fold("ক্যালেন্ডার").to_lowercase(), "other scripts keep their signs");
        assert_eq!(score("ক্যালেন্ডার", "ক্যাল"), Some(10));
    }

    #[test]
    fn first_letters_and_words_written_together_are_enough() {
        assert_eq!(score("PowerPoint", "pp"), Some(30));
        assert_eq!(score("Visual Studio Code", "vsc"), Some(30));
        assert_eq!(score("OneNote", "one note"), Some(32));
        assert_eq!(score("Visual Studio Code", "visualstudio"), Some(32));
    }

    #[test]
    fn a_slip_of_the_finger_is_forgiven_but_not_a_different_word() {
        for (name, typed) in [("Chrome", "chorme"), ("Chrome", "crhome"), ("Spotify", "spotfy"), ("Notepad", "notpad"), ("Calculator", "calcualtor"), ("Photoshop", "photoshpo"), ("Visual Studio Code", "vidual")] {
            assert!(score(name, typed).is_some_and(|s| s >= SLIPPED), "{typed}");
        }
        for (name, typed) in [("Word", "wort"), ("Paint", "pant")] {
            assert!(score(name, typed).is_some(), "{typed}");
        }
        for (name, typed) in [("Chrome", "chess"), ("Edge", "hedge"), ("Mail", "main street"), ("Word", "wd4"), ("Steam", "stop")] {
            assert_eq!(score(name, typed), None, "{typed}");
        }
        assert!(score("Notes", "notes") < score("Notes", "nots"));
    }

    #[test]
    fn the_letters_that_answer_are_marked() {
        assert_eq!(marks("Visual Studio Code", "stu"), [7..10]);
        assert_eq!(marks("Visual Studio Code", "code vis"), [0..3, 14..18]);
        assert_eq!(marks("Straße", "strasse"), [0..6]);
        assert_eq!(marks("Écran 😀 net", "net"), [9..12], "an emoji takes two places");
        assert_eq!(marks("resume", "sum"), [2..5]);
        assert_eq!(marks("Chrome", "chorme"), []);
        assert_eq!(marks("Chrome", ""), []);
    }
}
