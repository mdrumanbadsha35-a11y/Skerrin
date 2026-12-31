# Skerrin: notes for coding agents and contributors

A Dynamic-Island-style notch and a taskbar replacement ("the dock") for
Windows 11. One Rust program of about 3 MB, no framework, no web view. The
[README](README.md) says what it does for people; this file says how it works
and what to watch out for. Keep it true: when you change something described
here, change it here too.

## Skerrin, Islet and PixelPerch

Skerrin was called Islet from 2026-12-22 to 2026-12-24 (1.4.0 to 1.4.3): there are
dozens of other projects of that name, several of them islands for Windows. An
update from Islet, or a setup run beside it, takes its place with settings and
history (`setup/former.rs`). For that, for as long as copies of Islet may be out there:

- every release also has the setup as `Islet-Setup.exe`, which their updater asks for;
- the text that is signed begins with "Islet update", and the key stays the same;
- the repository must not be renamed back, nor another be made under the old
  name: GitHub sends their updater from the old address to the new one.

Before that it was PixelPerch, until 2026-12-22: the same code (MIT, copyright Rover1218;
keep `LICENSE`, the credit in the README and the "Support PixelPerch" link, which
goes to that author) with a name, logo, package, repository and update key of its
own. Issue numbers and dates before then are PixelPerch's. The program knows
nothing of an installed PixelPerch: don't run both, each would hide the taskbar.

## Commands

```powershell
cargo test --quiet                      # all tests; about half a minute
cargo build --release                   # 1 to 4 minutes (LTO)
powershell -ExecutionPolicy Bypass -File scripts\install.ps1    # build, then install to .\app and start
python scripts\make-icon.py             # the logo in every size (plain Python)
python scripts\pictures.py              # draws docs\pictures again (needs Pillow)
python scripts\film.py                  # the README's film and link.png (needs Pillow and numpy; with ffmpeg also dist\film.mp4)
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Version 1.2.3 -Notes "..." -Publish
powershell -ExecutionPolicy Bypass -File scripts\store.ps1      # the Microsoft Store's package, into dist
```

- Rust 2024, `windows` crate 0.101, MSVC toolchain. `.cargo/config.toml` links
  the C runtime statically, so no redistributable is needed.
- `#[ignore]`d tests touch the real PC (they read windows, start Office or
  LibreOffice, play with the tray). Read one before running it. Those called
  `picture_...` only draw pictures and are safe.
- On the owner's PC, Rust is in `E:\Rust` and everything the build writes
  belongs on `E:`, never on `C:`. `install.ps1` and `release.ps1` set this up.
  For cargo by hand, set:
  `RUSTUP_HOME=E:\Rust\rustup`, `CARGO_HOME=E:\Rust\cargo`,
  `TEMP` and `TMP` = `<repo>\.tmp`, and put `E:\Rust\cargo\bin` on `PATH`.
- `app\`, `.tmp\`, `dist\` and `target\` are not in git. `app\` is the owner's
  own installed copy, **with their settings and history in `app\data`**.

## How it is put together

**One UI thread, one `App`** (`src/app.rs`). It owns the config, graphics,
panels and tray icon, and reacts to window messages. Everything slow runs on a
thread from `net::spawn` (COM ready, multithreaded) and answers with an
`AppEvent` through `EventSender` (`src/events.rs`). Never block the UI thread.

**Drawing.** The glass, sizes and springs are Windows.UI.Composition visuals
(`src/render/island.rs`), animated by Windows itself: the app does no work per
frame. Content is drawn with Direct2D and DirectWrite through `Painter`
(`src/ui/painter.rs`), in DIPs, only when something changed. While drawing,
panels push `HitRegion`s; clicks are matched against those.

**Panels.** Each tab implements `Panel` (`src/panels/mod.rs`): `draw`,
`on_open`, `on_close`, `on_action`, `on_event`, and more with defaults
(`on_press` and `on_press_move` for selecting text, `on_hover` for what the
wheel is over, `holds_open` while it has the keyboard). A tab costs nothing
while closed: what it needs starts in `on_open` and stops in `on_close`. Two
work from the start: reminders are waited for (only while there are any), and
screen time is counted. Both end when their tab is switched off (`Drop`).

To add a tab: a variant in `PanelId` (names, title, glyph), a line in
`make_panel` (`app.rs`), its `Action` variant (`ui/hit.rs`), its place in
`PANELS` (`config/mod.rs`), a `picture_` test, and the README. People who have a
`panels` list of their own don't get a new tab from `PANELS`: add it to
`LATER_PANELS` and raise `PANELS_VERSION`, and it is added to their list once.
Settings lists every tab by itself.

What a tab keeps goes through `kept.rs`: a JSON file written whole or not at
all, and put aside as `.bad` when it can't be read. Text is typed into a
`Field` (one line) or a `TextBox` (several, with undo); both edit through `ui/edit.rs`. A tab
with a `Field` passes it keys and presses too (`on_key`, `on_press`, `on_press_move`), or its caret can't be moved.

**Changing tabs.** Pointing at a tab opens it (`HOVER_TAB_MS`), and shows its name
under it for a moment (`name_tab`, `IslandVisual::set_tip`): there is no room for
names in the row. The page has two surfaces (`panel`, `panel_back` in
`render/island.rs`). `turn_panel` swaps them before the new tab is drawn, so the
old page can leave while the new one comes in. A tab that fills the island isn't
on them.

**Popups.** Messages (`SizeClass::Popup` and `Call`) unfold and fold away at half the open
island's speed (`MESSAGE_EASE` in `app.rs`), with their words coming down and
going up; levels such as the volume stay quick. The Search tab closes at that
speed too, and Start's window never takes less than `start_exit_ms`: closed by a
key, both were gone before the eye saw them go.
A new message shows who wrote and what (`draw_message`); their picture and whether
it can be answered are only in Windows' own store and come a moment later
(`News::Looks`, `PopupKind::dress`), which must not make the popup come in anew.
A message without a line to answer in but with buttons is a question
(`SizeClass::Question`; `Choices` with two rows): it has them below; a list with one
button to confirm it becomes a button for each choice (`toast::choices`). Clicked, it fills with colour, gets
a tick once the app has the answer (`Press`), and only then goes. It stays longer, and
pointing at it doesn't open it, as the click is meant for a button. The island's window always has room for the open
island; while a message shows, `overlay::set_part` leaves only its own part, or all
that lies below it couldn't be clicked.
While Windows' Do Not Disturb is on, messages are listed and counted but don't pop
up (`windows_settings::quiet`); calls and Skerrin's own reminders do.
The battery's popup (`popups/battery.rs`) is said on plugging in and once each at 20
and 10 per cent. It is on at first: sleep and wake don't change it by themselves.

**Music** (`music/`). Everything comes from Windows' media controls, so a
browser's tab is a player like any other; there is nothing special for YouTube.
What is redrawn while it moves (the wave, a new line of lyrics) is drawn with the
display's frames (`Frames`) and timed with `glide::ticks_ms`: `SetTimer` and
`GetTickCount64` both move in 16 ms steps, and it stumbled. A long title isn't
redrawn at all: `ui/ticker.rs` works out its way, and `Slider` in
`render/island.rs` lets Windows slide it, at whatever rate the screen has. After a seek the
player reports the old place once more: `after_seek` holds the new one. Lyrics on
the closed island keep it at `SizeClass::Music` for the whole song. The bars follow the real sound
(`music/hear.rs`): Windows' process loopback of the player, or of everything but us where
the player isn't found by its name (`is_player`), split into four ranges 30 times a second.
`App::sync_hearing` runs it only while the bars can be seen, music plays and animations
are on; a PC that doesn't allow it (`Deaf`) gets the old swaying. A bar's height counts
from the loudest of late, so a quiet player dances too. `live_a_player_to_look_at` plays
bass, treble and silence as a player of its own. Shuffle and repeat
are there only where the player says they can be switched (`live_shuffle_and_repeat_reach_a_player_and_come_back`
plays such a player). Previous and
next (`does` in `music/panel.rs`) go to the start and the end where a player
offers neither; "previous" once more sends the browser back a page
(`music/browser.rs`), only while that video's tab is in front. A video's own subtitles can't be read from outside the browser,
so the Captions switch (`music/captions.rs`) runs Windows' Live captions with its
window below every screen and shows its text. Hidden outright, that window no
longer says what it writes; made see-through, it undoes that with the first word. It is in a job of ours, so it never goes on listening after us.

**Quick Controls** (`controls/`): two rows of tiles a page, on purpose: three,
and processor, memory and network numbers below them, were tried and looked
crammed (Performance has those). `ui/battery.rs` draws the battery here and on
the dock. Keep awake is a power request of the
process; screen time doesn't take it for a video. While the volume or brightness bar is
being moved, Windows' reports are only remembered (`Held`): they are from a moment ago,
and threw the bar back under a fast wheel.
A network is joined within the island (`Wifi::join`, `KeyPage`): on a thread, waiting for
Windows' word, as only its reason tells a wrong password from a network out of reach. The
password goes to Windows in a profile and nowhere else (`Secret` hides it from the log); the
profile of a try that failed goes again, or the one before comes back. Only what asks for more than a
password opens Windows' own list. The page while it joins (`draw_joining`) is one large sign:
its arcs light with Windows' own steps (`Step`), never by a timer. Which connection the dock shows is `network::connection`:
Windows names a VPN such as Tailscale as the connection even with no network under it.

**Config.** `data\config.toml` next to the exe. Every key is optional, unknown
keys are reported, and edits take effect at once (`config/watch.rs`). The
Settings window only changes single keys in the text (`settings/edit.rs`), so
comments and order stay.

| Folder | What is in it |
|---|---|
| `app.rs`, `layout.rs`, `presence.rs`, `monitors.rs` | the island: sizes, when it hides, goes slim or opens, which screen |
| `window/` | the overlay window, tray icon, hotkeys, keyboard hooks, watching other windows |
| `render/`, `ui/` | compositor visuals, devices, pictures; painter, tabs, text field, logos |
| `music/`, `search/`, `ai/`, `calendar/` (with reminders), `todo/`, `notes/`, `widgets/`, `wallpaper/`, `tools/`, `shelf/`, `taskmgr/`, `screentime/`, `clipboard/`, `notifications/`, `controls/` | one per tab |
| `popups/` | volume, brightness, Caps Lock and so on, and keeping Windows' own popups away |
| `preview/` | Space on a file in Explorer |
| `taskbar/` | the dock |
| `settings/` | the Settings window |
| `setup/`, `update/` | installing, package identity, removing; updates |
| `kept.rs`, `net.rs`, `log.rs`, `support.rs`, `autostart.rs` | small files in `data\`, web requests, debug output (never to disk), "this PC doesn't have that", starting with Windows |

Every file starts with a `//!` comment saying what it is for. Read that first.

## The dock

`src/taskbar/`. A thread-local `Host` on the UI thread owns a `Bar` per screen.

- **Speed** (`[taskbar] speed`): `IslandVisual::set_pace` scales its springs
  and fades; the bars get it from the config, popups from the thread-local
  `taskbar::pace()`, the zoom from `Lens::step(pace)`.
- **Going to full width** (`Widening` in `bar.rs`): glass and buttons are put
  in place together, frame by frame. The window gets room for all of it at the
  first step and keeps it afterwards, clipped to the dock: moving a window and
  the glass in it reach the screen a frame apart. So a dock's place on screen is
  `Bar::on_screen`, not its window's.
- **The clock** is only there at full width, and grows in with it
  (`with_clock_to_come`). Clicked, it opens the island's Calendar, or Windows'
  when that tab is off. The hover highlight goes by the button's own cell
  (`hover_shape`), never by the window: the dock doesn't start at its corner.
- **Whole width** (`wants_full`) also counts two windows side by side
  (`hide::side_by_side`).
- **Previews** (`peek.rs`, `peekbar.rs`): one window along the whole dock, in
  which the glass glides from button to button. Windows' pictures (DWM
  thumbnails) follow neither our visuals' springs nor their clip, so `step`
  moves everything and `cropped` cuts them off at the glass.

- **Clicking an app with several windows** goes to the one used last, then round
  (`click_action`); more windows than previews have room for open the list.
  An app that would stay hidden behind another's always-on-top window gets it out
  of the way (`uncover` in `winwatch.rs`): Claude's window once was one, and every
  click on the dock seemed to do nothing.
  Previews follow the pointer to another button only once it rests there
  (`TIMER_AIM` in `peekbar.rs`): a slanted way up to them crosses others.
- **Hiding Windows' taskbar** (`explorer.rs`): it is set to auto-hide and its
  windows are hidden. What it was before goes into `data\taskbar-hidden.txt`
  *first*, so every way out can restore it: quitting, the next start, and the
  watchdog (`--watchdog <pid>`, a second copy of the exe that waits for the
  first to end). Never change this order. Explorer shows its bar again whenever
  it likes, so a hook (`Keeper`) hides it at once; it must end before `restore`.
- **Calling a tucked dock** (`tuck.rs`, `hide.rs`): its window is then a strip of
  2 px, at the bottom along the whole edge. The time runs from the first touch,
  never from the last move.
- **Space for maximised windows** (`workarea.rs`): set without announcing it.
  Explorer puts its own value back whenever it hears of a change, and the two
  would argue for ever.
- **Right-clicking the dock** (`buttons.rs`, `dock_lines`) also offers
  Settings, Pause notch, Restart and Quit, so the tray icon can be hidden
  (`general.show_tray_icon`, on by default; its menu stays while shown). It
  is visible whenever the dock is off, whatever the switch says: then it is
  the only way to Settings and Quit.
- **Our Start** (`startmenu.rs`): the grid scrolls on the island's own spring
  (`Glide`), in DIP, and a wheel notch always ends on a whole row
  (`wheel_target`). The dock never takes the focus, so Start doesn't notice a
  click on it: `press_closes_start` closes it when the button goes down, and
  that same click never minimises the app in front (`after_start`). Its own
  button closes it on release.
  Windows' tools and developers' consoles (`StartApp::tool`) are found by typing
  only, manuals and web links not at all.
- **Searching** (`startsearch.rs`): typing in Start shows what was found in the
  place of the grid, and the dock's search button opens Start for searching only
  (`search_first`; the owner wanted this in the place of Windows' Search in
  December 2026). It is found by `src/search/`, shared with the island's tab:
  `matching.rs` (accents, first letters, a slip forgiven only when nothing
  answers as typed), `habits.rs` (what was opened after the same letters comes
  first), `units.rs`, and the files from Windows' index. Enter sends the words to
  the web only once nothing here is known to answer. A power switch is found by
  its name, never by a slip, and asks once more like its button.
  The island's tab is wide and low: there the best match is a card at the left
  (`draw_card`) and the groups are a list beside it (`grouped`, `lines_of`). The card's
  buttons are the lines of the right-click menu, but for pinning; for an app they are
  looked up on a thread (`News::Best`), as that reads files.
- **Right-clicking an app or a file** in Start or the island's Search
  (`appmenu.rs`): one menu for both, drawn within their own window, as Start closes
  when it loses the keyboard. It offers only what can be done: a Store app has no
  file location, and runs as administrator only when it is a desktop program inside.
  Pinning is the dock's (`toggle_pin_entry`, `AppEvent::TogglePin`).
- **Jump Lists** (`jumplist.rs`): read on demand when an app is right-clicked,
  capped in file size (2 MB) and time (120 ms). Recent and Frequent items come
  from `IApplicationDocumentLists` where Windows provides them; tasks, custom
  categories and pinned items come from `.customDestinations-ms` and
  `.automaticDestinations-ms`. Items launch through their shell link, PIDL or
  activation manager, never raw command lines, and any missing or malformed file
  is skipped so the rest of the menu stays usable. Tall menus drop lines from
  the longest non-Tasks list first (Tasks last) to fit the screen
  (`flyout::fit_jump_sections`).
- **Tray icons** (`tray/`): our own `Shell_TrayWnd` window gets them first and
  passes everything on to Windows' taskbar. Icons of programs run as
  administrator never reach us, nor do those added while Windows' taskbar is in
  front of ours (at sign-in, when everything starts at once); `held.rs` adopts
  them. An adopted icon doesn't say where its clicks go, so until its app has
  answered `ask_silent` it is "silent": a click opens its program instead.
- **Space previews** (`preview/handler.rs`): pictures and text are drawn by
  us; any other file goes to the preview handler Windows has for its kind
  (the one Explorer's Alt+P pane uses), nothing named. Out of process only
  (`CLSCTX_LOCAL_SERVER`, never loaded into ours), driven from a thread of its
  own so a hung handler can't stop the island, and unloaded when the preview
  closes. `cargo test live_preview_handlers -- --ignored --nocapture` opens a
  file of each kind from Downloads, Documents… (`PREVIEW_ONLY=pdf`,
  `PREVIEW_WAIT=15` for slow ones) and saves what was drawn in `.tmp/handlers`.
- **Apps that leave the taskbar and come back** (`tray/host.rs`): an app that
  goes to the tray calls `ITaskbarList::DeleteTab`, and later `AddTab`. Windows
  finds the taskbar for that through the `TaskbandHWND` property of the first
  `Shell_TrayWnd`, which is ours. Without Explorer's own value on it, `AddTab`
  fails, the window keeps its `ITaskList_Deleted` mark, and the app is missing
  from the dock until it is restarted. `AddTab` sends no message either, so the
  dock looks again half a second after a window has changed.
- **Re-entrancy**: menus and COM calls pump messages while `Host` is borrowed.
  Messages that come then are queued (`Deferred`). Keep to that pattern, or it
  panics, and a panic ends the app (`panic = "abort"`).
- **Pins** are imported from Windows once, then kept in the config.
- **Grouping** (`matches_pin`): when a pin and a window both name an app id, the
  id alone decides, as on Windows; else the program does. A browser's profiles
  each name their own, so each gets a button, with the icon, name and command
  its window gives Windows (`relaunch.rs`).
- `[taskbar] preview = true` draws the dock over Windows' taskbar without
  hiding it. Use that to look at changes.
- **Icons on hover**: some apps ship another drawing for large sizes
  (DBeaver). The zoom takes the largest size with the dock icon's outline,
  else that icon made larger (`icons::zoom_pixels`); `audit_icon_sizes_match`
  checks every pin and window.
- **Squares behind packaged apps' icons**: older builds of Windows 11 (22H2) hand
  out the logo on one. Then the app's own file without it is taken
  (`icons::bare_logo`). Newer builds don't do this, so it can't be seen there.

The island and dock must survive "minimise all" and "show desktop": while that
happens, the desktop briefly looks like a fullscreen window, so both look again
once the windows have settled (`window/foreground.rs`, `TIMER_SETTLE` in
`app.rs`, `taskbar/tuck.rs`).

## The tour, the news and the crash note

- **Tour and news** (`src/guide.rs`): one panel (`PanelId::Guide`) that fills the island.
  It isn't a tab: `show_guide` in `app.rs` puts it behind the others, and it goes when the
  island closes or a tab is opened (`drop_guide`). The tour comes by itself only on the very
  first start, when the data folder is still empty (`first` in `main.rs`). After an
  update a popup (`PopupKind::Tell`) leads to the news. **A release with something new
  gets a line at the top of `NEWS`**, with its version and words in every language; a
  release with fixes only gets none, and then no page is offered.
- **Crash note** (`src/crash.rs`): a panic or a fault writes `data\crash.new`, and the next
  start makes it `crash.txt` and says so once. Only words written in the program are
  taken: an error's own can have a message or a name in them. It is written without the
  heap. Its tests crash a process of their own. `skerrin.exe+1A2B` is a place in that
  release's build.

## Setup, identity, updates

There is **one exe with several jobs** (`src/setup/mod.rs`):

| Started as | Does |
|---|---|
| a name containing "setup", no arguments | the install window |
| `--install-to <dir>` | installs silently, without setting up notifications |
| `--silent` | the same where Skerrin is or usually goes; `--silent --install-to <dir>` too. For winget |
| `--update <dir>` | takes the place of the app in `<dir>` and starts it |
| `--uninstall` | copies itself to the temp folder and continues there as `--uninstall-from <dir>`; with `--silent` after it without a window, and the data stays |
| `--trust`, `--untrust` | as administrator: the certificate, nothing else |
| `--settings`, `--watchdog <pid>` | opens Settings; see "The dock" |
| anything else | the app |

Installing is per user: no administrator, an entry in `HKCU\...\Uninstall`, a
Start menu shortcut, and the Run entry the app itself writes at its start.

**Starting with Windows** (`autostart.rs`): a task at sign-in, which needs no
administrator for one's own account. Windows works off the Run entries one
after another and late, and once waited 30 seconds for another program before
ours. (#109 was declined for
needing an administrator; it doesn't.) The Run entry is only the fallback, and "off" in Task Manager is kept to.
Started this early (`--at-sign-in`), the app waits for Explorer's window, and the
dock for its taskbar (`sync_taskbar_at_start`).

**The black island.** Signed in within seconds of Windows' start, a window made in
the first half second never gets the glass: it stays black as long as it lives.
New brushes, a new visual tree or a new target in it change nothing, only a new
window does (measured with `live_glass_by_the_moment_it_was_made`). So at
sign-in the island isn't shown until it has moved to a new window, 1.5 seconds
after the start and mostly still behind the sign-in screen, and it moves once
more when that has gone (`renew_window`, `next_move` in `app.rs`). `App::face` is the window it is seen and used in; `App::hwnd` stays the
app's own, for messages and timers, and hidden from then on. Use the right one.

**Which graphics chip**: the one the main screen hangs on (`screens_adapter` in
`render/device.rs`). On a laptop that is the frugal one; on a PC with a graphics
card, pictures no longer cross from one chip to the other.

**Package identity** (`setup/identity.rs`). Reading notifications needs one. A
small signed package (`package\skerrin.msix`) with an "external location"
gives it to the exe in its folder.

- Windows ends every process of a package when the package is removed. So the
  setup must not belong to it: as built, the manifest names a package that
  doesn't exist (`Skerrin.SetupApp`), and installing writes the same bytes
  with `Skerrin.Personal`. Both names have the same length on purpose.
- The certificate's key was destroyed after signing (`make-package.ps1`), so
  trusting it can't be abused. A new package therefore means a new certificate
  and one more administrator question for everybody. Avoid changing
  `package\content`.
- The setup runs in the downloads folder and asks for an administrator, so it
  loads DLLs only from System32 (`build.rs`, `setup::run`). Keep that.

**Updates** (`src/update/`). 20 seconds after the start and then every ten
minutes, the app reads `update.json` from the newest GitHub release. It holds
the version, size, SHA-256 and an ECDSA P-256 signature over all three, checked
with `res\update-key.txt`. A newer version is fetched, checked, and offered; it
is installed only on a click.

- `signed_text` in `update/offer.rs` and the text in `scripts\sign-update.ps1`
  must stay the same.
- To try updates without GitHub, build with `SKERRIN_FEED` set to an address
  such as `http://127.0.0.1:8765/` and serve the two files there. `release.ps1`
  clears that variable.

## Making a release

1. Everything committed, tests green, on the branch that is pushed; something new has its
   line in `NEWS` (`src/guide.rs`), under the version it comes with.
2. The update key is in `..\Islet-Keys\update-key.txt`, next to the
   repository, never inside it. **Never print, commit or upload it.** If it is
   lost, installed copies can't be updated any more. Don't run `make-keys.ps1`
   on a PC without it: that would make a different key.
3. `scripts\release.ps1 -Version X.Y.Z -Notes "..." -Publish` (with `-Gh <path>`
   if the GitHub CLI isn't on `PATH`). It sets the version in `Cargo.toml`,
   tests, builds (without the builder's folders in the exe), signs, commits, tags, pushes, and creates the release with
   both files. Without `-Publish` it only fills `dist\`.
4. If it stops after the tag was pushed, create the release by hand with the
   files in `dist\`:
   `gh release create vX.Y.Z dist\Skerrin-Setup.exe dist\update.json --latest`.
5. A release must always have these files, under exactly these names, and
   `Islet-Setup.exe` too: see the top of this file.

## winget

`scripts\winget.ps1`, run by `release.ps1`, writes the three files for Microsoft's list of
packages (`Skerrin.Skerrin`) into `dist\winget`. They work from 1.4.9 on: the setup before
that has no `--silent`. They go in as a pull request to `microsoft/winget-pkgs`, one for each
version, from the owner's account. **Never send one without their word.** The first, 1.4.9, was
approved on 2026-12-31 (microsoft/winget-pkgs#517010), six days after it was sent; the owner has
signed Microsoft's agreement. A version left out is no harm: the app updates itself.

## The Microsoft Store's copy

Skerrin's name is reserved in Partner Center since 2026-12-31, and its identity is in
`package\store\AppxManifest.xml`; it hasn't been sent in for review yet. A new
version is a GitHub release and one upload there, which only the owner can do.
The owner wants every feature in this copy too: what a rule may be against is told
openly in the notes for the reviewers (`listing.md`), and only the owner takes something out.

`cargo --features store`, built and packed by `scripts\store.ps1` into
`dist\Skerrin-Store-<version>.msix`. It is unsigned: the Store signs it. What
to fill in there is in `package\store\listing.md`; its pictures come from
`python scripts\pictures.py store`. `src/store.rs` is the only new module;
everywhere else, look for `STORE`. What is different, and why:

- **No setup, no updater, no certificate.** Windows installs, updates and
  removes it, and the package itself gives the identity. `build.rs` leaves the
  `<msix>` line out of the manifest.
- **Files** are in the package's local folder, as its own folder is read-only.
  Text is sealed for the Windows account (`kept.rs`): Store policy 10.5.4 asks
  for encryption. Copies from password managers are left out at first.
- **Starting with Windows** is the manifest's `startupTask`, not a Run entry.
- **Registry values are written by Windows' reg.exe** (`controls/registry.rs`).
  What a packaged app writes itself goes to a private registry that Windows
  never reads. A process from outside the package doesn't have that, but our own
  exe always belongs to the package, however it is started.
- **Quick Controls switch directly, as in the normal copy.** The owner decided
  so, knowing that policy 10.2.8 asks for official ways and that night light,
  nearby sharing, energy saver, airplane mode and mono audio have none. If
  Microsoft objects, let that tile open its page in Windows' Settings.
- **It is told before it is removed or updated**: `WM_ENDSESSION` with
  `ENDSESSION_CLOSEAPP`. Then it quits and gives Windows' taskbar back
  (`is_being_closed`). The watchdog can't: Windows ends it too. After an update
  Windows opens the app again (`come_back_after_updates`).

It has its own target folder, so it can't end up in a release. Run the tests in
both variants. When `PRIVACY.md` stops being true, change it: the Store links to
it.

## Decisions already made

- **Light above all.** No background polling beyond the cursor check of the
  closed island and, while screen time is on, one look every five seconds at
  which window is in front, with one in six also at what runs; no web view, few
  dependencies. `scripts\measure.ps1` measures; results go into
  `docs\footprint.md`.
- **All data next to the exe**, in `data\`, with limits on its size. Private
  clipboard text is sealed with DPAPI.
- **Nothing goes online unasked** except the look for updates, which has a
  switch. New services need a row in the README's "What goes online".
- **No features that drive other apps' windows.** A tab with mute and end
  buttons for calls was built and taken out again: it broke with every update
  of the apps. (WhatsApp's ringing window is the exception, see below.) Snap zones and a colour picker were declined too.
- **The shelf never copies, moves or deletes files itself.** It keeps paths. What
  it is given is never taken as a move; dragged out, the target copies, or
  moves when the user has chosen that.
- **Screen time** knows apps by name and minutes only: no titles, no addresses.
  Background time counts only apps that were in front in the kept days (most of
  what runs is no app), never Windows' own, and only while someone is there.
- **Updates are never silent** and always signed.
- **Files are never overwritten** by the converter, and originals only read.
  Office is used in its own hidden process with macros off; an Office the user
  works in is left alone.
- **It has to work on every PC**: other drives, screens, scales, languages, no
  battery, no microphone, no Office. Missing things are greyed out or left out
  (`support.rs`).
- Don't take code or layouts from other notch apps; several have licences that
  forbid it.
- **Also declined:** progress bars on dock icons (#13), an app drawer, one switch to hide all Windows banners (#24), and anything
  built on undocumented Windows parts that break with updates.
- **The list of notifications** has one card for each sender (an app and the title it
  gave), low enough that three fit; closing a card closes all of theirs. The rest of
  a long message is a click away.
- **Notifications in full** (`notifications/detail.rs`): a click fills the island
  with one and all others of its sender, a second click within Windows'
  double-click time opens the app. The first click opens at once, so the second
  lands on the page (`on_press`). Windows gives an app no buttons of others'
  notifications, so `answer.rs` reads the one opened from Windows' own store
  (`wpndatabase.db`, read only, with `winsqlite3.dll`). That file is
  undocumented; the owner asked for answers knowing this rule, and without it
  the page simply has no buttons. Answers go back the documented way, through
  the app's `INotificationActivationCallback`; an app that names none (older Store
  apps, as Realtek's) gets no line to answer in, and its buttons are pressed on Windows'
  own banner (`banners::press`, UI Automation): it has them hidden too, but only for the
  seconds it would show, and takes no press while it slides in (`SETTLES_MS`). Later than
  that they are pressed in Windows' notification centre, opened unseen for a moment
  (`press_in_centre`; most are folded in there and have no buttons until unfolded): it must be shown again after, or it stays unseen for the user too.
  Only the one notification with just the same words counts (`button_of`), as a button
  may allow something; if none or two have them, the centre is left open. A choice is picked from the banner's list
  first (`choose`), and only confirmed once it is seen to be the chosen one.
  `live_an_answer_reaches_an_app_that_only_windows_can_call` tries it. Pictures come from this PC only, never from the web.
  What moves on the page is worked out while drawing, from when it began
  (`eased`, `part`); `runs` keeps it being drawn until all has come to rest, and
  no longer. `picture_a_page_in_motion` draws moments of it.
  Never send an answer to a real person when trying things.
- **Calls** (`PopupKind::Call`): each new notification is looked at in that same
  store, and one that says it is a call (`scenario="incomingCall"` or a looping
  ring) gets a banner of its own with the app's buttons. It goes when Windows
  takes the notification away. While it
  shows, the pointer doesn't open the island: the click would land on a tab that has
  come under it. A message that is pointed at opens in full (`NotifAction::Peek`), and
  its line has the keyboard (the owner asked for that in December 2026), but only when
  there is something to answer, and not within `TYPING_MS` of a key pressed: the rest
  of a sentence written elsewhere would go to somebody. A click
  within `MEANT_MS` of that was meant for the small message: it puts the cursor in the
  line to answer and presses nothing, as the button to call may be under it. Not when the pointer was there before it came: then
  the message only stays longer (`PopupQueue::hold`).
- **WhatsApp's calls** (`popups/calls.rs`) ring in a window of its own, without
  a notification. The one exception to not driving other apps' windows, which
  the owner asked for in December 2026 knowing that an update of WhatsApp may
  break it. The window is read and pressed through UI Automation, on a thread,
  only during a call, by WhatsApp's own names for its parts (the constants at the
  top; they are the same in every language), and ringing also by its shape should
  they change (`ring_by_shape`). After an update of WhatsApp that breaks it, look
  for the new names in `WhatsApp.Design\Voip\*.xbf` in its folder: names only,
  its code isn't taken apart. A group's call has Open and Ignore, and is joined in
  the window, which then stays, as does a video call's. Of the window with the chats only the row above one is read (see `dial`).
  When the shape isn't there, no banner comes and WhatsApp's window rings as
  before. It is one window for the whole call. While the island shows the call
  it is kept below every screen (`put_away`), never hidden or minimised, and made see-through, as it puts itself back in
  the middle several times while it grows (`guard`, from before the press). A button pressed
  there shows its tooltip, a window of its own that Windows puts on the screen: `tips`. The window
  also takes the keyboard then, which goes back to the window before; only going
  to it from another window (`Asked`) means the user wants it. Minimised by the
  user it turns into a small window (`is_small`) without a button to hang up: on
  a voice call that is sent away too, and made large again (`enlarge`) before a
  button is pressed. Whether the microphone is off is read from the large window
  only: the small one's switch keeps its name. Whenever the island can't show the call, the
  window must come back (`bring_back`, `let_go`, `leave_ringing_to_its_window`,
  and at the next start). A video call's window is left where it is.
  The closed island then shows `App::talk`: the bars follow how loud WhatsApp
  plays (`listen`), pointing at it opens a card with hang up, microphone and
  window, and a click beside those opens the island.
  `live_a_window_is_read_and_its_button_pressed`
  tries it on a stand-in window; never press in a real call yourself.
  When a call begins or ends WhatsApp brings up its chats; `keep_scene` puts
  that window back as it stood, once.
  A call that stops ringing and was neither answered nor declined here (`CalledYou`) becomes
  an entry of our own among the notifications, in the caller's card (`store::is_ours`:
  Windows knows nothing of it, so it is kept apart from its list, and until the app ends).
  It says "Called you", not "missed": answered or declined on the phone looks the same from here.
  Hanging up ends the call on the island at once; should WhatsApp not have taken it, it
  comes back (`App::hung_up`).
  Calling somebody from a message (`dial`) opens their chat as a click on the
  notification does, and presses the call button above it (the owner asked for
  that in December 2026). WhatsApp's link for calls (`whatsapp://newcall`) was tried
  first: it asks for a phone number and once more whether to call, and then calls
  nobody. The button is known by its row (`button_in_row`): the sender's name, then
  video, voice, search and more, looked at twice and pressed once. In any other row
  nothing is pressed, and the chat is left open. Only parts that say this name are
  asked for, and their row; nothing else on that page is read or driven. There is no
  way in for a voice message.
- **Windows' banners** are only hidden as they come (`popups/banners.rs`,
  `only_here`), never switched off in Windows, and only while the island shows
  the same ones. A banner's window has no height when it appears, so it is hidden
  as it grows; Windows shows it again by itself next time. Off at first: a call's buttons are on Windows' banner alone.
  Windows starts the process with the banners when the first one comes, so one
  hook (`COMING`) sees windows appear in any process; it also has the list read at
  once (`BannerCame`). One that comes while the island is open pops up when it
  closes, unless its tab was open.
- **New popups start off** (Wi-Fi, a Bluetooth device going away): sleep and
  wake would otherwise show them every time.
- **Contributors' PRs are run locally and tried by the owner before merging.**
  A Calculator tab (#77) and Tidy desktop (#52) stay open until users ask:
  the tab row is full enough, and Windows and Search already cover sums.
- **Declined in December 2026:** hover previews on the real desktop (Aero Peek,
  #75), more dock shortcuts and a default tab (#105: they make it messy), a
  Fences-style organiser (#106) and Windows 10 (#111). Files in
  `package\` that sign or pack never come from a pull request.
  Also: a password for Notes (#125), a widget ecosystem (#126), dots for apps
  with several windows (#129), a Task View button (#132), moving the island or
  CPU and memory on it (#133), app folders (#134), Windows' own right-click menu
  (#138) and lyrics from NetEase (#141).

## Style

- Comments and texts are short, plain English that says *why*. Test names are
  sentences about behaviour (`a_running_program_can_be_replaced`).
- Work out positions and decisions in pure functions and test those; keep the
  Win32 part thin.
- Errors are handled or logged with `log::debug`; user-facing ones are one
  short sentence without codes.
- Commits: `feat:`, `fix:`, `docs:`, `test:`, `chore:`, `refactor:`, `build:`.
- Some files have CRLF line endings, some LF. Keep what the file has.

## Looking at the result

`painter::shot` draws without a window. `shot::take` and `shot::clear` write
raw BGRA pictures into the folder named in `NP_SHOTS`; `shot::tab` draws a whole
tab, `shot::landscape` and `shot::app_icon` stand in for real pictures. This is
the safest way to check a change, and the README's pictures are made like this.
Never put real content of anybody's PC into pictures, tests or logs.

`scripts\film.py` moves the film's pictures by copies of the app's own numbers
(springs, page turns, fades): change them there too. The scripts leave out the
Settings window's pictures, as those change the language for all the others.

Draw a changed tab at the usual width and at the narrowest one (`NP_WIDTH=520`,
`layout::OPEN_WIDTH_MIN`), and with long values. A hanging island's contents are
narrower than `expanded_w`: its shoulders take 12 on each side.

When trying things in the running app on somebody's PC:

- Check first that no fullscreen game or call is going on.
- Put back the pointer, the clipboard and `config.toml`. Don't print the
  clipboard, window titles or network names.
- Don't switch the microphone, Wi-Fi, Bluetooth or display mode. Don't close or
  move windows that aren't ours.
- Don't turn the dock on or off for the user, and ask before restarting
  Explorer.

## Pitfalls that cost time before

- Setting a composition property plainly is ignored while a spring still runs on
  it (nearly a second), even after `StopAnimation`. Put things in place with
  `at_once2`/`at_once3` (`render/island.rs`), and set the plain value too: a
  spring started right after starts from the plain value, not the key frame.
  The ignored `live_highlight_*` and `live_shape_*` tests there show a small
  window and read its pixels.
- Bash heredocs here drop a backslash before `,`, `;` and `u` in some scripts:
  write code with backslashes through the editor, not `cat <<EOF` or `python -c`.
- A popup pushed while the island is open, hidden or paused is dropped. One that
  must be seen says so in `PopupKind::can_wait` and is shown afterwards.
- A character outside the basic plane (an emoji) comes as two `WM_CHAR`s;
  `app.rs` joins them.
- Explorer moves dragged files itself and then reports that nothing was done. It
  moves to another drive only when the preferred drop effect says so
  (`clipboard/dragout.rs`).
- Names in a program's version resource may come with a wrong length; they end at
  the first zero (`first_string` in `taskmgr/sys.rs`).
- `WM_CLOSE` to the app's windows is not "quit". `WM_APP_QUIT` is.
- **The app ends itself with `TerminateProcess`** (`end` in `main.rs`). With a plain
  exit, thread-locals let go of the graphics device after Windows has stopped the
  driver's threads; Intel's driver then loops for ever, and not even Task Manager
  can end it.
- A running exe can be renamed but not deleted. Updating relies on that;
  `skerrin.old` is removed at the next start.
- The text painter centres vertically in its rectangle. Give text only the
  height of the lines it needs.
- Text on a composition surface must sit at whole pixels, or it shakes from one
  redraw to the next (`place` in `painter.rs`).
- Windows' "Transparency effects" may be off. Then there is no blur, and a
  denser tint is used (`render::glass_tint`).
- `SHGetFileInfo`-style icon bitmaps may have plain instead of premultiplied
  alpha; `render/image.rs` fixes that.
- In PowerShell 5.1, `$null` for a string parameter of a P/Invoke becomes "".
  Use `[NullString]::Value`.
- `Remove-Item -DeleteKey` works only with a literal `Cert:\` path, not through
  the pipeline.
- **Windows answers late in Quick Controls.** It says yes to a radio before it
  has switched it, needs seconds for the Bluetooth list right after, and lets the
  first Wi-Fi list wait until the user answered its question about location. So
  lists are read on threads of their own, a switch is waited for (`until`), and
  the panel skips states from before its last click (`is_old`).

## Calendars by link

`calendar/ics.rs` reads iCalendar files. Repeats are worked out in
`calendar/repeat.rs`, and time zones come from Windows' own ICU
(`calendar/zone.rs`), Outlook's Windows names too. The `rrule` and `chrono-tz`
crates did this until 1.2.10 and made the program 40% bigger; they are now in
`[dev-dependencies]` only, where the tests compare our answers with theirs.
Don't bring them back into the program. Rules with BYWEEKNO or BYHOUR, or more
often than daily, are not worked out: such an event is shown once.
A title is kept to 200 characters (`TITLE_MOST`) and drawn on up to about four
lines (`Row::fit` in `calendar/panel.rs`). `calendar/feeds.rs`
keeps the links sealed with DPAPI in `data\calendars.json`, fetches every 30
minutes on its own thread and holds the events in memory only. The secret link
is never logged or shown. Settings' page is `settings/calendars.rs`.

## Reminders

`calendar/remind.rs` keeps them, `calendar/words.rs` reads what is typed. One that
comes again (`calendar/every.rs`) is kept once, with its next time; the later days
only show it (`Reminder::on`). Once said it is a plain one that is over, and the
next goes into the list; those missed while the PC was off aren't said one by
one. "At 9" in one that comes again is always the morning: which half of the day
is meant must not depend on when it was typed. Todo's dates use the same words but
not `read_every`: tasks don't come again. The popup's buttons (`SNOOZES`) move
the reminder that was said, so the day has it once.

## Where it stands

The owner's list of features is complete as of 1.1.3. They asked for no further
suggestions: fix what is reported, and build something new only when asked.
Since then, work follows GitHub issues: each fix is its own commit naming the
issue, the issue is closed with "coming in the next update", and releases
gather several days of fixes.

The first release after PixelPerch 1.3.0: 1.4.0 (2026-12-22), as Islet. New in that one, and where it is:

- **Opacity** (`[island] opacity`, 20 to 100): `Theme::with_opacity`. One the
  user chose skips the minimum `render::glass_tint` keeps when there is no blur.
- **Windows accent colour** (`[general] windows_accent`): for themes without an
  accent of their own; it follows when Windows' changes.
- **Hidden closed island** (`[island] idle = "hidden"`).
- **Drive cards** (`widgets/drives.rs`) open the drive in File Explorer.
- **Smooth wheel and a thin scrollbar** in the island's lists.
- **Tray icons on every screen** (`[taskbar] tray = "all"`), Jump Lists, and
  previews through Windows' own handlers: see "The dock" above.
- The island follows the pointer to another screen while a fullscreen app hides
  it, and screens whose brightness can't be set are remembered, not asked again
  at every start.

Updates come about once a week. Open issues and pull requests are looked at
every 7 days. A pull request does one thing and names its issue (`Fixes #123`).

The wiki is a git repository of its own (`Skerrin.wiki.git`, branch
`master`); when the README or a decision changes, so does it.

## Not proven yet

- An update of the Store's copy through the Store.
- Two screens with different scales have only been tested as logic.
- Converting while the user's own Office is open, and icons of administrator
  programs that identify themselves only by GUID.
- Windows on ARM: the x64 build should run emulated; nobody has tried.
