//! What a notification has besides its words: the app's own buttons, a field to
//! answer in, pictures. Read from the XML the app gave Windows.

use windows::Data::Xml::Dom::{IXmlNode, XmlDocument};
use windows::core::HSTRING;

use crate::i18n::tr;

/// Longer ones are no notification (Windows takes 5 KB from an app).
const MOST_CHARS: usize = 64 * 1024;

/// How a click gets back to the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum By {
    /// Windows calls the app.
    #[default]
    App,
    /// A link is opened.
    Link,
    /// The app is one Windows alone can call: by its own banner.
    Banner,
}

/// What a button of a call does, for its colour and picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Does {
    #[default]
    Other,
    Answer,
    AnswerVideo,
    Decline,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    pub label: String,
    pub args: String,
    pub by: By,
    pub does: Does,
    /// It stands for a choice from the app's list.
    pub choice: Option<Choice>,
}

/// One of the choices in a list, and the button that confirms it.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// The list's name and this choice's, as the app calls them.
    pub list: String,
    pub id: String,
    /// What Windows' banner has on the button.
    pub confirm: String,
}

/// More choices than there is room for aren't offered: one could be missing.
pub const CHOICES_MOST: usize = 6;

/// A list with a single button to confirm it is a question with an answer for
/// each choice. None where it is anything else.
fn choices(list: &str, all: &[(String, String)], buttons: &[Button]) -> Option<Vec<Button>> {
    let [confirm] = buttons else { return None };
    if confirm.by == By::Link || all.len() < 2 || all.iter().any(|(_, l)| l.is_empty() || l.starts_with("ms-resource:")) {
        return None;
    }
    let of = |(id, label): &(String, String)| Button {
        label: label.clone(),
        choice: Some(Choice { list: list.into(), id: id.clone(), confirm: confirm.label.clone() }),
        ..confirm.clone()
    };
    Some(if all.len() > CHOICES_MOST { Vec::new() } else { all.iter().map(of).collect() })
}

/// By the app's own colour for it, or else by its words: what an app tells
/// itself is English in every language.
pub fn does(style: &str, args: &str, label: &str) -> Does {
    let words = format!("{args} {label}").to_lowercase();
    let has = |list: &[&str]| list.iter().any(|w| words.contains(w));
    if style.eq_ignore_ascii_case("Critical") || (style.is_empty() && has(&["decline", "reject", "hangup", "hang up", "hang_up", "ignore", "refuse", "dismiss"])) {
        Does::Decline
    } else if style.eq_ignore_ascii_case("Success") || has(&["accept", "answer", "join"]) {
        if has(&["video"]) { Does::AnswerVideo } else { Does::Answer }
    } else {
        Does::Other
    }
}

/// A line to write an answer in.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    id: String,
    /// The app's own hint, in its language; may be empty.
    pub hint: String,
    /// What its button tells the app.
    send: Button,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Toast {
    /// Somebody calls: it rings until it is answered.
    pub call: bool,
    /// What a click on the notification itself tells the app.
    pub launch: String,
    pub by: By,
    pub field: Option<Field>,
    /// The other buttons.
    pub buttons: Vec<Button>,
    /// The other inputs as they stand: an app gets them all with any button.
    rest: Vec<(String, String)>,
    /// Who it is from (a contact's picture), and a picture in the message.
    pub face: Option<String>,
    pub picture: Option<String>,
}

impl Toast {
    /// What sending `text` gives the app: the button's words and the inputs.
    pub fn answer(&self, text: &str) -> Option<(Button, Vec<(String, String)>)> {
        let f = self.field.as_ref()?;
        Some((f.send.clone(), std::iter::once((f.id.clone(), text.to_string())).chain(self.rest.clone()).collect()))
    }

    /// The inputs for a button that isn't the answer's.
    pub fn inputs(&self) -> Vec<(String, String)> {
        self.field.iter().map(|f| (f.id.clone(), String::new())).chain(self.rest.clone()).collect()
    }
}

/// `xml` as a document, without its first line: that names the encoding the
/// file had, which a string no longer has.
pub fn document(xml: &str) -> Option<XmlDocument> {
    let xml = xml.trim_start_matches('\u{feff}').trim_start();
    let body = if xml.starts_with("<?xml") { &xml[xml.find("?>")? + 2..] } else { xml };
    let doc = XmlDocument::new().ok()?;
    doc.LoadXml(&HSTRING::from(body)).ok()?;
    Some(doc)
}

/// Windows shows no more lines than these.
const LINES_MOST: usize = 3;

/// The lines Windows shows of it, its heading first.
pub fn words(xml: &str) -> Vec<String> {
    let Some(doc) = document(xml) else { return Vec::new() };
    let lines = |binding: &str| -> Vec<String> {
        let all = doc.SelectNodes(&HSTRING::from(format!("//visual/binding{binding}/text[not(@placement)]")));
        let all = all.map(|l| l.into_iter().filter_map(|n| n.InnerText().ok()).map(|t| t.to_string_lossy()).collect::<Vec<_>>()).unwrap_or_default();
        all.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).take(LINES_MOST).collect()
    };
    // Others with it are for older versions of Windows.
    let new = lines("[@template='ToastGeneric']");
    if new.is_empty() { lines("[1]") } else { new }
}

/// The attribute `name` of `n`; empty when it has none.
pub fn attr(n: &IXmlNode, name: &str) -> String {
    let found = n.Attributes().and_then(|a| a.GetNamedItem(&HSTRING::from(name))).and_then(|a| a.InnerText());
    found.map(|s| s.to_string_lossy()).unwrap_or_default()
}

fn nodes(doc: &XmlDocument, path: &str) -> Vec<IXmlNode> {
    doc.SelectNodes(&HSTRING::from(path)).map(|l| l.into_iter().collect()).unwrap_or_default()
}

fn by(n: &IXmlNode) -> By {
    if attr(n, "activationType").eq_ignore_ascii_case("protocol") { By::Link } else { By::App }
}

pub fn read(xml: &str) -> Option<Toast> {
    if xml.len() > MOST_CHARS {
        return None;
    }
    let doc = document(xml)?;
    let root = nodes(&doc, "/toast").into_iter().next()?;
    let mut t = Toast { launch: attr(&root, "launch"), by: by(&root), ..Toast::default() };

    let sound = nodes(&doc, "/toast/audio").first().map(|n| attr(n, "src").to_ascii_lowercase()).unwrap_or_default();
    t.call = attr(&root, "scenario").eq_ignore_ascii_case("incomingCall") || sound.contains("looping.call");

    let mut line = None;
    let mut lists: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for n in nodes(&doc, "/toast/actions/input") {
        let id = attr(&n, "id");
        if attr(&n, "type").eq_ignore_ascii_case("selection") {
            let first = || n.SelectSingleNode(&HSTRING::from("selection")).map(|s| attr(&s, "id")).unwrap_or_default();
            let chosen = Some(attr(&n, "defaultInput")).filter(|d| !d.is_empty()).unwrap_or_else(first);
            let all = n.SelectNodes(&HSTRING::from("selection")).map(|l| l.into_iter().map(|s| (attr(&s, "id"), attr(&s, "content").trim().to_string())).collect()).unwrap_or_default();
            lists.push((id.clone(), all));
            t.rest.push((id, chosen));
        } else if line.is_none() {
            line = Some((id, attr(&n, "placeHolderContent")));
        } else {
            t.rest.push((id, attr(&n, "defaultInput")));
        }
    }
    let mut send = None;
    for n in nodes(&doc, "/toast/actions/action") {
        // Windows' own (snooze, dismiss) mean something on its banner only.
        let theirs = attr(&n, "activationType").eq_ignore_ascii_case("system") || attr(&n, "placement").eq_ignore_ascii_case("contextMenu");
        if theirs {
            continue;
        }
        let label = Some(attr(&n, "content")).filter(|c| !c.trim().is_empty()).unwrap_or_else(|| attr(&n, "hint-toolTip"));
        let args = attr(&n, "arguments");
        let does = if t.call { does(&attr(&n, "hint-buttonStyle"), &args, &label) } else { Does::Other };
        let label = match does {
            Does::Decline if label.trim().is_empty() => tr("Decline"),
            Does::Answer | Does::AnswerVideo if label.trim().is_empty() => tr("Answer"),
            _ => label.trim(),
        };
        let b = Button { label: label.to_string(), args, by: by(&n), does, choice: None };
        let of = attr(&n, "hint-inputId");
        if send.is_none() && b.by == By::App && line.as_ref().is_some_and(|(id, _)| !of.is_empty() && of == *id) {
            send = Some(b);
        } else if !b.label.is_empty() && !b.label.starts_with("ms-resource:") {
            t.buttons.push(b);
        }
    }
    // An app that doesn't say which button sends means the first.
    if line.is_some() && send.is_none() {
        send = t.buttons.iter().position(|b| b.by == By::App).map(|i| t.buttons.remove(i));
    }
    if let ([(list, all)], None) = (&lists[..], &send)
        && let Some(b) = choices(list, all, &t.buttons)
    {
        t.buttons = b;
    }
    t.field = line.zip(send).map(|((id, hint), send)| Field { id, hint, send });

    for n in nodes(&doc, "/toast/visual/binding//image") {
        let (src, place) = (attr(&n, "src"), attr(&n, "placement"));
        let into = if place.eq_ignore_ascii_case("appLogoOverride") { &mut t.face } else { &mut t.picture };
        if !src.is_empty() && into.is_none() {
            *into = Some(src);
        }
    }
    Some(t)
}

/// A one-time code in a message (sign-in codes): 4 to 8 digits, perhaps in two
/// halves, and only when the message speaks of a code. Years and prices don't.
pub fn code_in(text: &str) -> Option<String> {
    const WORDS: [&str; 22] = [
        "code", "otp", "passcode", "pin", "verif", "kod", "código", "codigo", "cód", "mã", "код", "验证码", "驗證碼", "認証", "コード", "인증", "코드", "קוד", "कोड", "ओटीपी",
        "কোড", "ওটিপি",
    ];
    let low = text.to_lowercase();
    if !WORDS.iter().any(|w| low.contains(w)) {
        return None;
    }
    let c: Vec<char> = text.chars().collect();
    let digit = |i: usize| c.get(i).is_some_and(char::is_ascii_digit);
    let mut i = 0;
    while i < c.len() {
        if !digit(i) {
            i += 1;
            continue;
        }
        let start = i;
        let mut code = String::new();
        while digit(i) || (matches!(c.get(i), Some(' ' | '-')) && code.len() == 3 && (i + 1..i + 4).all(digit) && !digit(i + 4)) {
            if digit(i) {
                code.push(c[i]);
            }
            i += 1;
        }
        // Part of a word, a price, a date or a phone number.
        let joined = |at: Option<&char>| at.is_some_and(|x| x.is_ascii_alphanumeric() || matches!(x, '+' | '/' | '$' | '€' | '£'));
        let goes_on = matches!(c.get(i), Some('.' | ',' | ':' | '-')) && digit(i + 1);
        let came = start > 1 && matches!(c[start - 1], '.' | ',' | ':' | '-') && digit(start - 2);
        if (4..=8).contains(&code.len()) && !goes_on && !came && !joined(start.checked_sub(1).and_then(|b| c.get(b))) && !joined(c.get(i)) {
            return Some(code);
        }
    }
    None
}

/// The first web address in a message.
pub fn link_in(text: &str) -> Option<String> {
    let word = text.split_whitespace().find(|w| w.starts_with("https://") || w.starts_with("http://"))?;
    let end = word.trim_end_matches(['.', ',', ')', '!', '?', ';', ':', '"', '\'', '>', '…']);
    host(end).is_some().then(|| end.to_string())
}

/// Where a web address goes, to say so before it is opened.
pub fn host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let all = rest.split(['/', '?', '#', '\\']).next()?;
    // What comes before an @ is a name, made to look like the place.
    let host = all.rsplit('@').next()?;
    (host.contains('.') && !host.contains(char::is_control)).then_some(host)
}

pub const WHATSAPP: &str = "5319275A.WhatsAppDesktop_";

/// Whether a WhatsApp notification is from one person, who could be called back,
/// read from what a click on it would tell the app. Not so for a group.
pub fn from_a_person(launch: &str) -> bool {
    let Some(tag) = launch.split('&').find_map(|p| p.strip_prefix("tag=")) else { return false };
    let id = crate::taskbar::jumplist::percent_decode(tag);
    id.split_once('@').is_some_and(|(number, kind)| (5..=20).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()) && matches!(kind, "lid" | "c.us" | "s.whatsapp.net"))
}

/// Whether an app's link may be opened: a page or another app's, never a file
/// or a place in Windows' shell.
pub fn may_open(link: &str) -> bool {
    let Some((scheme, _)) = link.split_once(':') else { return false };
    let sound = scheme.len() > 1 && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    let never = ["file", "shell", "javascript", "vbscript", "data", "ms-msdt", "search-ms", "search"];
    sound && !never.iter().any(|n| scheme.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = r#"<?xml version="1.0" encoding="utf-8"?><toast launch="chat=7&amp;open=1"><visual><binding template="ToastGeneric"><text>Anna</text><text>Lunch?</text><image placement="appLogoOverride" src="C:\Pictures\anna.png"/><image src="C:\Pictures\menu.png"/></binding></visual><actions><input id="words" type="text" placeHolderContent="Type a message"/><input id="when" type="selection" defaultInput="15"><selection id="5" content="5"/><selection id="15" content="15"/></input><action content="Send" arguments="reply=7" hint-inputId="words" activationType="background"/><action content="Like" arguments="like=7"/><action content="Page" arguments="https://example.com" activationType="protocol"/><action activationType="system" arguments="dismiss" content=""/><action placement="contextMenu" content="Mute" arguments="mute"/></actions></toast>"#;

    #[test]
    fn a_chats_answer_goes_back_with_its_own_button_and_every_input() {
        let t = read(CHAT).unwrap();
        assert_eq!((t.launch.as_str(), t.by), ("chat=7&open=1", By::App));
        assert_eq!(t.field.as_ref().unwrap().hint, "Type a message");
        let (button, inputs) = t.answer("At one").unwrap();
        assert_eq!(button.args, "reply=7");
        assert_eq!(inputs, [("words".into(), "At one".into()), ("when".into(), "15".into())]);
        assert_eq!(t.buttons.iter().map(|b| (b.label.as_str(), b.by)).collect::<Vec<_>>(), [("Like", By::App), ("Page", By::Link)], "not Windows' own");
        assert_eq!((t.face.as_deref(), t.picture.as_deref()), (Some(r"C:\Pictures\anna.png"), Some(r"C:\Pictures\menu.png")));
    }

    #[test]
    fn a_call_is_known_and_so_is_what_its_buttons_do() {
        let call = |how: &str, actions: &str| read(&format!("<toast {how}><visual/><actions>{actions}</actions></toast>")).unwrap();
        let t = call(
            "scenario='incomingCall'",
            "<action content='Rechazar' arguments='call=7&amp;do=decline'/><action content='' arguments='acceptVideo'/><action content='Antworten' arguments='x' hint-buttonStyle='Success'/><action content='Nachricht' arguments='text'/>",
        );
        assert!(t.call);
        assert_eq!(t.buttons.iter().map(|b| b.does).collect::<Vec<_>>(), [Does::Decline, Does::AnswerVideo, Does::Answer, Does::Other]);
        assert!(!t.buttons[1].label.is_empty(), "a picture alone gets a word");
        assert!(read("<toast><visual/><audio src='ms-winsoundevent:Notification.Looping.Call2' loop='true'/></toast>").unwrap().call, "it rings");
        let invited = call("", "<action content='Accept' arguments='accept'/>");
        assert!(!invited.call && invited.buttons[0].does == Does::Other, "an invitation is no call");
    }

    #[test]
    fn a_field_without_a_button_of_its_own_uses_the_first() {
        let t = read(r#"<toast><visual/><actions><input id="a" type="text"/><action content="OK" arguments="ok"/></actions></toast>"#).unwrap();
        assert_eq!(t.answer("x").unwrap().0.args, "ok");
        assert!(t.buttons.is_empty());
    }

    #[test]
    fn a_plain_one_has_nothing_to_answer_and_nonsense_is_no_notification() {
        let t = read("<toast><visual><binding template='ToastGeneric'><text>Hi</text></binding></visual></toast>").unwrap();
        assert_eq!(t, Toast::default());
        assert!(t.answer("x").is_none());
        assert_eq!(read("<toast"), None);
        assert_eq!(read(""), None);
    }

    #[test]
    fn a_sign_in_code_is_found_but_no_year_price_or_number() {
        assert_eq!(code_in("Your code is 481920.").as_deref(), Some("481920"));
        assert_eq!(code_in("481 920 is your verification code").as_deref(), Some("481920"));
        assert_eq!(code_in("G-48192 is your code"), Some("48192".into()));
        assert_eq!(code_in("您的验证码是4821,请勿告诉他人").as_deref(), Some("4821"));
        assert_eq!(code_in("See you in 2027"), None, "speaks of no code");
        assert_eq!(code_in("Code of conduct: 1.2500 or $4000, +491234567"), None);
    }

    #[test]
    fn each_choice_of_a_list_is_a_button_that_confirms_it() {
        let ask = |options: usize, buttons: &str| {
            let all: String = (0..options).map(|i| format!("<selection id='d{i}' content='Device {i}'/>")).collect();
            read(&format!("<toast><visual/><actions><input id='which' type='selection' defaultInput='d0'>{all}</input>{buttons}</actions></toast>")).unwrap()
        };
        let ok = "<action content='OK' arguments='done'/>";
        let t = ask(3, ok);
        assert_eq!(t.buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["Device 0", "Device 1", "Device 2"]);
        assert_eq!(t.buttons[2].choice, Some(Choice { list: "which".into(), id: "d2".into(), confirm: "OK".into() }));
        assert_eq!(t.buttons[2].args, "done");
        assert!(ask(CHOICES_MOST + 1, ok).buttons.is_empty(), "never only some of them");
        let two = ask(3, "<action content='Snooze' arguments='s'/><action content='Done' arguments='d'/>");
        assert_eq!(two.buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["Snooze", "Done"], "not clear what a choice alone would do");
    }

    #[test]
    fn a_link_is_named_by_where_it_really_goes() {
        assert_eq!(link_in("Look: https://example.com/a?b=1.").as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(link_in("no link"), None);
        assert_eq!(host("https://bank.com@evil.example/x"), Some("evil.example"));
        assert_eq!(host("https://nowhere"), None);
    }

    #[test]
    fn a_person_on_whatsapp_can_be_called_back_but_no_group() {
        let person = |tag: &str| from_a_person(&format!("action=open&key=false_1&tag={tag}"));
        assert!(person("123456789012345%40lid") && person("491234567@c.us"));
        for no in ["123456789%40g.us", "12%40lid", "12345x%40lid", "123456%26video%40lid", "123456", ""] {
            assert!(!person(no), "{no}");
        }
        assert!(!from_a_person("open"));
    }

    #[test]
    fn its_words_are_the_lines_windows_shows() {
        assert_eq!(words(CHAT), ["Anna", "Lunch?"]);
        let more = "<toast><visual><binding template='ToastText02'><text>Old</text></binding><binding template='ToastGeneric'><text> Asks </text><text/><text>May I?</text><text placement='attribution'>by Mail</text></binding></visual></toast>";
        assert_eq!(words(more), ["Asks", "May I?"]);
        assert_eq!(words("<toast><visual><binding template='ToastText02'><text>Old</text></binding></visual></toast>"), ["Old"]);
        assert!(words("nothing").is_empty());
    }

    #[test]
    fn an_apps_link_opens_pages_and_apps_but_no_files() {
        assert!(may_open("https://example.com") && may_open("whatsapp:chat"));
        for bad in ["file:///C:/a.exe", r"C:\a.exe", "shell:startup", "notes", ":x", "FILE://x"] {
            assert!(!may_open(bad), "{bad}");
        }
    }
}
