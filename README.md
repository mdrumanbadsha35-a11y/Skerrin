<div align="center">

<img src="package/content/Assets/logo.png" width="96" alt="Skerrin's logo">

# Skerrin

**An ultra-smooth Dynamic Island for Windows 11, with a modern search,
a glass dock and a Start menu of its own.**

[![Latest release](https://img.shields.io/github/v/release/mdrumanbadsha35-a11y/Skerrin)](https://github.com/mdrumanbadsha35-a11y/Skerrin/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![Windows 11](https://img.shields.io/badge/Windows-11-0078D4)
![Written in Rust](https://img.shields.io/badge/written_in-Rust-B7410E)

### [⬇ Download Skerrin-Setup.exe](https://github.com/mdrumanbadsha35-a11y/Skerrin/releases/latest/download/Skerrin-Setup.exe)

or `winget install Skerrin.Skerrin`

About 3 MB · free and open source · no account

![The island opens with music, a search finds an app, a reminder is typed, tabs glide by, a file is dropped on the shelf, a reminder pops up and is put off, icons grow along the dock, and the Start menu opens and finds an app](docs/pictures/film.webp)

</div>

Most of the time Skerrin is a small pill with the time on it. Point at it and it
unfolds into whatever you need right now: the song that is playing, a search
box, the thing you copied an hour ago, a reminder. Move away and it folds up
again. If you like, it also swaps the taskbar for a dock made of the same glass.

## What makes it special

### Ultra-smooth animation

Everything moves on springs, as things do in the real world: the island unfolds,
pages glide past each other, icons grow under the pointer, and a button fills
with colour when you click it. Windows itself moves the glass, at your screen's
own rate, be it 60 or 240 Hz. The music's bars dance to the sound that is really
playing.

### A modern search

![Search: the best match as a large card with buttons, and apps, settings and files beside it](docs/pictures/search.png)

One box for apps, files and Windows' settings, there as soon as you type.

- **It forgives.** Typing mistakes, missing accents, first letters only: it still
  finds it.
- **It learns.** What you opened for the same letters comes first next time.
- **It answers.** "12*7" and "10 km in miles" need no calculator.
- **It acts.** Open, start as administrator, show in its folder or copy, right
  from the result.
- **It keeps to itself.** Nothing you type goes online, unless you choose to
  search the web.

### A Start menu of its own

![The Start menu with all apps in a grid, and beside it with "cal" typed and the Calculator found](docs/pictures/start.png)

Made of the same glass as the island: your pinned apps, all the others in a grid
that glides, the same search built in, and the power buttons below. It comes with
the dock, which takes the place of the taskbar when you switch it on.

### And it stays out of the way

- **Light.** One small program without a browser inside. It usually takes 15 to
  40 MB of memory and next to no processor time.
- **Private.** No account, no tracking. What it keeps stays in one folder on
  your PC.
- **Polite.** It hides for games and fullscreen videos and becomes a thin line
  over maximised windows. It can also stay hidden until you point at it, which
  is good for OLED screens.

![The closed island](docs/pictures/closed.png)

> Skerrin was called Islet until version 1.4.3. If you have that, it updates itself
> to Skerrin and keeps your settings.
>
> Skerrin grew out of [PixelPerch](https://github.com/Rover1218/PixelPerch) by
> Rover1218 and its contributors. It is a project of its own now, and thankful
> for that start.

## Contents

[What makes it special](#what-makes-it-special) · [Install](#install) · [The island](#the-island) · [The dock](#the-dock) ·
[File preview](#file-preview) · [Updates](#updates) · [Uninstall](#uninstall) ·
[What goes online](#what-goes-online) · [Your data](#your-data) ·
[Questions](#questions) · [Build it yourself](#build-it-yourself) ·
[Contributing](#contributing) · [Licence](#licence)

## Install

You need Windows 11.

1. Download
   [Skerrin-Setup.exe](https://github.com/mdrumanbadsha35-a11y/Skerrin/releases/latest/download/Skerrin-Setup.exe)
   and open it.
2. Windows may say "Windows protected your PC", because the file isn't signed
   with a paid certificate. Click **More info**, then **Run anyway**.
3. Click **Install**. You can pick another folder first.
4. Windows asks for permission once. Say **Yes** to see notifications in the
   island. With **No** everything else still works, and you can allow it later
   in the Notifications tab.

Skerrin starts right away, and again each time you sign in (Settings has a
switch for that).

<img src="docs/pictures/setup.png" width="520" alt="The setup window">

<details>
<summary><b>What is that one permission for?</b></summary>

Windows lets an app read notifications only if it belongs to a *package*, and
accepts a package only if it trusts the certificate that signed it. Skerrin
carries a tiny package with a certificate of its own, and adding that to this
PC's "Trusted People" needs an administrator's Yes. The key behind the
certificate signed this one package and was then destroyed, so nothing else can
be signed with it. Uninstalling takes both away again.

</details>

<details>
<summary><b>With one command (winget)</b></summary>

winget comes with Windows 11. Open Terminal and type:

```powershell
winget install Skerrin.Skerrin
```

No window opens, and Skerrin starts by itself. You can allow notifications later in
the Notifications tab. winget can be a version behind for some days; Skerrin then
offers you the newest one itself.

</details>

<details>
<summary><b>Without installing (portable)</b></summary>

Download
[Skerrin-portable-x64.zip](https://github.com/mdrumanbadsha35-a11y/Skerrin/releases/latest/download/Skerrin-portable-x64.zip),
unzip it anywhere and open `skerrin.exe` inside. It is the same app: its settings
stay in a `data` folder beside it, and updates replace it where it is.

</details>

With **Smart App Control** switched on, Windows may block the setup altogether,
as it does with most small unsigned apps.

## The island

On its first start Skerrin shows a short tour. You can have it again, and what is
new in this version, in **Settings, Data & about**.

Point at the pill to open it. For Settings, right-click Skerrin's icon near the
clock. Every tab can be switched on or off there.

| | |
|---|---|
| **Music.** Whatever plays on your PC, YouTube in the browser included, with a seek bar, volume, lyrics and captions.<br>![Music](docs/pictures/music.png) | **Search** (Alt+Space). Apps, settings and files, the best match large with what you can do with it. Before you type, the last 10 things you opened.<br>![Search works out a sum](docs/pictures/search-sum.png) |
| **Calendar.** The month and your reminders. Write "call mum 6pm" and the island tells you then.<br>![Calendar](docs/pictures/calendar.png) | **Todo.** Tasks to tick off. "Pay rent friday" gets that day, and what is late turns red.<br>![Todo](docs/pictures/todo.png) |
| **Clipboard.** What you copied, to paste, pin, search or drag out.<br>![Clipboard](docs/pictures/clipboard.png) | **File shelf.** Drop files on the island, go to another folder or app, and drag them out again.<br>![File shelf](docs/pictures/shelf.png) |
| **Quick Controls.** Volume, brightness, Wi-Fi, Bluetooth, night light and more.<br>![Quick Controls](docs/pictures/controls.png) | **Notifications.** Those of Windows' notification centre. Point at one that pops up, or click one, to read all of it and to answer; double-click it to open its app, or swipe it aside. A call, WhatsApp's too, shows who it is, with buttons to answer or decline. While you talk, the closed island shows the caller, the time and their voice as moving bars; point at it to hang up or switch the microphone off.<br>![Notifications](docs/pictures/notifications.png) |
| **Notes.** Write something down. It saves itself.<br>![Notes](docs/pictures/notes.png) | **Widgets.** Weather, a timer, and your drives, which open with a click.<br>![Widgets](docs/pictures/widgets.png) |
| **Wallpapers.** Calm, Nature, Space and others, cut to your screen. "Daily" brings a new one every day.<br>![Wallpapers](docs/pictures/wallpapers.png) | **Tools.** Screenshots, and files into other formats.<br>![Tools](docs/pictures/tools.png) |
| **Task Manager.** What your PC is doing, and an ✕ to end an app.<br>![Task Manager](docs/pictures/taskmgr.png) | **Screen time.** How long you used each app, today and in the last 7 days.<br>![Screen time](docs/pictures/screentime.png) |
| **AI.** ChatGPT, Claude, Gemini and others, one click away in your browser.<br>![AI](docs/pictures/ai.png) | |

*Skerrin draws these pictures itself, with made-up content.*

### Popups

![A reminder pops up, with the buttons Done, In 10 min and In 1 hour](docs/pictures/reminder.png)

Volume, brightness, microphone, Caps Lock, Bluetooth devices, the battery (when it
starts to charge, at 20% and at 10%), reminders and new notifications show in the
island for a moment. A Wi-Fi network joined or left, and a Bluetooth device going
away, can too. Those two are off at first, in **Settings, Popups**.

A new message shows who wrote and what. Point at it to read all of it, and write
your answer at once. Others can see your screen? Switch **Text of
messages** off there, and only the name shows. When an app asks something, its buttons are
right there. While Windows' Do Not Disturb is on,
messages don't pop up; you find them in the Notifications tab.

A WhatsApp call nobody answered on the PC is noted in the caller's card in the
Notifications tab: "Called you". One you answered on your phone looks the same from
here, so it is noted too.

### Music, lyrics and captions

The Music tab has two switches under the seek bar:

- **Lyrics** shows the line being sung, in the tab and on the closed island.
- **Captions** shows what is being said, in the same two places. Windows' own
  live captions write it down, on your PC; which languages they know is up to
  Windows.

The bars on the closed island move with the music itself, from bass at the left to
treble at the right, and so do those on the cover and the wave of the seek bar.
The sound is only looked at on your PC and never kept.

Players that let others switch them, as many music apps do, also get **shuffle**
and **repeat** there: off, the whole list, or one track. Websites offer neither.

The previous and next buttons work with every app that uses Windows' media
controls. Where a website offers neither, they go to the start and the end of
the video. Press previous again within a few seconds and it goes back to the
video before, while its tab is in front.

### Your look

**Settings, Appearance** has several sets of colours. "Wallpaper" takes its
colour from your desktop picture and changes with it, **Windows accent colour**
uses the one you picked in Windows, and **Opacity** sets how much shows through
the glass.

With nothing playing, the closed island can be a clock, a thin line, an empty
pill, or nothing at all until you point at it (**Hidden**).

Skerrin speaks 13 languages: English, Deutsch, Español, Français, हिन्दी, 日本語,
한국어, Português (Brasil), Русский, Türkçe, Tiếng Việt, 简体中文 and עברית. It
follows Windows, or pick one in **Settings, General**.

### Keys

| Key | What it does |
|---|---|
| Alt+Space | Search. Enter opens, Ctrl+Enter shows the file's folder, Esc closes |
| Ctrl+Print Screen | Screenshot: drag over an area or click a window; Enter takes the whole screen, Esc nothing |
| Space on a file in Explorer | Preview |
| Win+1 to Win+9 | The dock's apps, while the dock is on |

Search and screenshots can have other keys, or none, in Settings. Alt+Space
normally opens a window's menu; that comes back when you pick another key.

### Reminders

Type what and when into the box in the Calendar tab, and press Enter. While you
type, the line above says what was understood.

| You write | You are told |
|---|---|
| call mum 6pm | today at 18:00, or on the day you picked in the calendar |
| dentist tomorrow 9:30 | tomorrow at 9:30 |
| report friday 10am | next Friday at 10:00 |
| tea in 5 min | five minutes from now |
| take pills every day 8am | every day at 8:00 |
| gym every mon and thu 18:00 | on these days, every week |
| rent every month on the 1st | on the 1st of every month at 9:00 |

"Every 2 weeks", "every weekday" and "every year" work too. Or click the sign in
front of a reminder: it goes from once to every day, week, month and year.
Removing one that comes again removes all that are still to come.

When its time comes, the reminder has three buttons: **Done**, **In 10 min** and
**In 1 hour**.

Days with a reminder have a dot; a daily one has it only on its next day. If a game hides the island at that moment, you
hear the sound and see the reminder afterwards. If the PC was off, you see it at
the next start.

### Your calendars

The Calendar tab can also show the events of Google Calendar, Outlook or
Todoist, each calendar in a colour of its own. In **Settings, Calendar**, pick
where your calendar is, follow the three steps to copy its secret link, and
press **Paste link**. Skerrin checks it at once and says how many events it found.

There is no sign-in, and Skerrin only reads the calendar, every half hour. It
tells you ten minutes before an event; the same page can switch that off.

### The file shelf

Hold the files over the pill until it opens, and drop them on "Keep on the
shelf". They stay where they are; the shelf only remembers them. The switch at
the top says what dragging out does:

- **Copy**: the original stays, and the file stays on the shelf for the next
  place.
- **Move**: the file goes to the new folder and leaves the shelf.

### Convert files

Choose files in the Tools tab, or drag them onto the island and drop them on
"Convert". The new file goes next to the original, which is never changed or
overwritten.

| From | Into |
| --- | --- |
| Pictures | PNG, JPG, TIFF, BMP, or one PDF of several |
| Sound | MP3, M4A, WAV, FLAC |
| Video | MP4, a smaller MP4, or just the sound |
| PDF | Word, text, a picture of each page |
| Word, RTF, ODT, text | PDF, Word, text, RTF, pictures |
| Excel, ODS, CSV | PDF, Excel, CSV (a file for each sheet) |
| PowerPoint, ODP | PDF, PowerPoint, pictures |

Documents need Microsoft Office or LibreOffice (free) on the PC. Pictures,
sound, video and PDF pages need nothing. It all happens on your PC. Files with a
password, and videos Windows can't play, can't be converted.

### Quick Controls

A click on a tile switches it. The **›** opens a page inside the island: Wi-Fi
networks, Bluetooth devices, accessibility, projecting and casting. To join a new
network, type its password right there. Scroll over
the tiles for more, among them Keep awake, Dark mode, Voice typing, Show
desktop, Lock and Sleep. What your PC doesn't have is grey and comes last.

The line underneath shows the time and date, and the battery with the time it
has left. Click either for its page in Windows' Settings. Keep awake lasts until
you switch it off or Skerrin ends.

## The dock

![The dock](docs/pictures/dock.png)

The dock is off at first. Switch it on in **Settings, Taskbar**, and it takes
the place of Windows' taskbar, with:

- your pinned and running apps, live previews of their windows, and a count of
  unread notifications
- tray icons (on the main screen or on every one), battery and microphone
- a clock while the dock has its full width; a click on it opens the island's
  Calendar

**Where it goes.** At the bottom, top, left or right, on one screen or all,
hanging from the edge like the island or floating. It can hide while a window is
maximised, always, or never, and it takes its whole width while a window is
maximised or two share the screen side by side.

**Clicking.** An app with several windows opens the one you used last, and the
next clicks go to its others. Point at it to pick one from the previews. Drag
apps to reorder them, or drop a file on one to open it there.

**Right-clicking.** An app shows its Jump List (recent items and tasks), and
**End task** when that is on in Windows' settings. The Start button shows
Windows' quick links (as Win+X). The dock itself offers Task Manager, Settings,
Pause notch, Restart and Quit, and Windows' own taskbar back. So you can hide
the tray icon in **Settings, General** while the dock is on.

If Skerrin ever stops unexpectedly, Windows' taskbar comes back by itself.

### The Start menu

While the dock is on, its Start button and the Windows key open a menu made of
the same glass. Type to find an
app, scroll through all of them, or keep to the ones you pinned. Below are
Settings and the power buttons.

**Searching.** Just start typing, or click the search button beside Start. The
best match stands on top, then apps, Windows' settings and your files; Tab
goes from one kind to the next. Typing mistakes and missing accents don't matter,
and what you opened before for the same letters comes first. It also works out
sums ("12*7") and measures ("10 km in miles"). Ctrl+Enter starts an app as
administrator, or shows a file in its folder.

**Right-clicking** an app, here or in the island's Search, offers to run it as
administrator, open its file location, and pin it to the dock or take it off.

## File preview

Select a file in Explorer or on the desktop and press **Space**. The arrow keys
go on to the next file; Space or Esc closes it. Pictures and text always work;
other files, such as PDF and Office ones, work when Windows has a preview for
them. A folder lists what it holds: click an item to look at it, double-click to
open it.

## Updates

Skerrin looks for a new version here on GitHub every ten minutes. When there is
one, an **Update** button shows in the island. One click puts it in place, and
your settings stay. Nothing is installed without that click, and only updates
signed with this project's own key are accepted.

To look right now: **Settings, Data & about**. To switch it off: **Settings,
General**.

### When something goes wrong

Should Skerrin ever crash, it keeps a small note on your PC: its version, the
Windows build, and where in the program it stopped. No words, names or folders of
yours are in it, and it is sent nowhere. **Settings, Data & about** then has a button
that shows it, and one that copies it and opens the page to report a bug.

## Uninstall

**Windows Settings, Apps, Installed apps, Skerrin, Uninstall.** You can keep your
settings and history, or delete them too.

## What goes online

Only this. Nothing about you or your files is sent.

| Service | When | What it gets |
|---|---|---|
| GitHub | every ten minutes, with "Look for updates" on | a request for the newest version |
| Open-Meteo | in the Widgets tab, once you typed a place | that place |
| Wallhaven, Picsum, Bing | in the Wallpapers tab, and once a day with "Daily" on | the section you look at |
| LRCLIB | while music plays, with "Synced lyrics" on (off at first) | the song's title and artist |
| Your calendar's service (Google Calendar, Outlook, Todoist) | every half hour, once you pasted its link in Settings, Calendar | a request for that calendar, by its link |
| Google | only when you pick "Search the web for …" | the words you typed |

As with any website, these services see your internet address. The whole
[privacy page](PRIVACY.md) is short, too.

## Your data

Everything is in the `data` folder next to `skerrin.exe`. Unless you chose another
folder, that is `%LOCALAPPDATA%\Programs\Skerrin\data`.

| What | Where |
|---|---|
| Settings | `config.toml` |
| Clipboard history (at most 200 items; pictures at most 200 MB) | `clipboard\` |
| Screenshots, until you delete them | `screenshots\` |
| Wallpapers you picked, and a copy of your own one | `wallpapers\` |
| The last things opened from Search | `search.json` |
| What you open most, and after typing what, so it comes first | `search-habits.json`, always encrypted |
| Notes | `notes.json` |
| Reminders, until a week after their time | `reminders.json` |
| The links of the calendars you follow, always encrypted (their events are not kept) | `calendars.json` |
| Where the files on the shelf are, not the files themselves | `shelf.json` |
| How long each app was in front and in the background, for at most 14 days | `screentime.json` |
| Where in the program the last crash was, if there ever was one | `crash.txt` |

Copies from password managers are encrypted, so only your Windows account can
read them. You can also leave them out, in Settings.

**Screen time** never leaves your PC. It counts only names of apps and minutes,
not what you do in them. "Background" is how long an app ran behind another one,
also in the tray, while you were at the PC; it counts for apps you opened in the
last days, and isn't part of the total. To stop it, switch the tab off in
**Settings, Tabs**; the bin in the tab deletes what was counted.

## Questions

**I see every notification twice.** Windows still shows its own banner. Switch
on **Hide Windows' banners** in **Settings, Notifications**.

**A song doesn't show up.** The app that plays it must appear in Windows' own
media controls. Browsers, Spotify and most players do.

**Can I use it together with PixelPerch?** Better not: both replace the taskbar.
Quit or uninstall one of them.

**Something is wrong.**
[Open an issue](https://github.com/mdrumanbadsha35-a11y/Skerrin/issues) and say
what you did, what happened, and your Windows version.

## Build it yourself

You need [Rust](https://rustup.rs) with the Visual Studio C++ build tools.

```powershell
git clone https://github.com/mdrumanbadsha35-a11y/Skerrin
cd Skerrin
cargo test
cargo build --release
```

`target\release\skerrin.exe` is the app. Renamed to `Skerrin-Setup.exe` it is the
setup. How the code is put together and how releases are made is in
[CLAUDE.md](CLAUDE.md), for people as well as for coding agents.

## Contributing

Help is welcome:

1. Pick an [open issue](https://github.com/mdrumanbadsha35-a11y/Skerrin/issues), or
   open one first if yours isn't there.
2. Open a pull request that names it (`Fixes #123`).
3. **Keep it small: one fix or one feature per pull request.** Small ones are
   checked and merged much sooner.
4. Fill in the pull request template and follow
   [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

[MIT](LICENSE). Skerrin is based on
[PixelPerch](https://github.com/Rover1218/PixelPerch), copyright Rover1218. The
logos in `res/brands` belong to their owners and are only used to point to their
services; see [res/brands/LICENSE.txt](res/brands/LICENSE.txt). Skerrin has
nothing to do with Microsoft, Apple or any of the services it links to.
