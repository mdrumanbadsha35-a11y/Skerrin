# What to fill in at the Microsoft Store

In Partner Center, on Skerrin's page, click **Start submission**. The page
names are the ones there. Copy the texts as they are.

## Pricing and availability

Leave everything as it is. **Base price**: Free.

## Properties

- **Category**: Personalization. No subcategory is needed.
- **Second category**: Productivity
- **Personal information**: Yes
- **Privacy policy**: https://github.com/mdrumanbadsha35-a11y/Skerrin/blob/main/PRIVACY.md
- **Website**: https://github.com/mdrumanbadsha35-a11y/Skerrin
- **Support contact**: https://github.com/mdrumanbadsha35-a11y/Skerrin/issues
- **Product declarations**: untick "Windows can include this product's data in
  automatic backups to OneDrive". The clipboard history belongs on the PC only.
  Leave the others as they are.

## Age ratings

It is an app, not a game. Answer truthfully; these are the facts:

- no violence, sex, drugs, gambling or bad language
- no chat or sharing between users, no purchases
- it doesn't find out or share where the user is: the weather is for a place
  they type. Windows only asks about location because it counts the list of
  Wi-Fi networks as that
- it shows pictures from the internet (wallpapers) and opens websites in the
  user's browser, but isn't a browser

## Packages

Upload `dist\Skerrin-Store-<version>.msix`. Device family: only Windows 10/11
Desktop.

## Store listing: English (United States)

### Description

```text
Skerrin puts a small pill at the top of your screen. Point at it, and it opens into an island with the things you use all day. Move away, and it is small again.

WHAT IS IN THE ISLAND
• Music: whatever plays on your PC, with a seek bar, volume and, if you like, synced lyrics
• Search: apps, settings and files as you type, with Alt+Space. It forgives typing mistakes and works out sums
• Calendar and reminders: write "call mum 6pm" and the island tells you then
• Clipboard history: paste, pin, search or drag out what you copied
• Quick Controls: volume, brightness, Bluetooth and more, and Wi-Fi with joining a new network
• Notifications: read them in full, and answer where the app allows it. WhatsApp's incoming calls show there too
• File shelf: drop files on the island, go to another folder, and drag them out again
• Tools: screenshots, and pictures, sound, video and documents into other formats
• Widgets: weather, your drives and a timer
• Wallpapers: pick one, or get a new one every day
• Notes, screen time, a small task manager, and links to AI assistants

Every tab can be switched off. Volume, brightness, Caps Lock and new notifications show in the island for a moment.

A DOCK, IF YOU WANT ONE
Skerrin also has a glass dock that you can use in place of the Windows taskbar. It is off until you switch it on in Settings, Taskbar. It comes with a Start menu of its own, with your pinned apps, all the others and the same search. While it is on, the Windows taskbar is hidden; switch the dock off and it is back.

PREVIEW FILES
Select a file in File Explorer and press Space to look at it.

PRIVATE
No account, no ads, no tracking. Your clipboard, notes and screen time stay on your PC, and their text is encrypted for your Windows account. Notifications are only shown, never saved; switch the tab off and they aren't read. A Wi-Fi password you type goes to Windows only. The code is open for everyone to read.

GOOD TO KNOW
• For Windows 11
• Converting documents needs Microsoft Office or LibreOffice on the PC; pictures, sound and video need nothing
• Weather, wallpapers and lyrics need the internet
• WhatsApp's calls need its Windows app, and may stop showing in the island after an update of it
• Skerrin isn't made by or connected with Microsoft, WhatsApp or any other app it shows
```

### Short description

```text
A small pill at the top of your screen that opens into music, search, reminders, clipboard history, quick controls and more. With an optional glass dock. No account, no ads, no tracking.
```

### What's new in this version

Leave it empty the first time.

### Product features (one per box)

```text
Music controls with seek bar and optional lyrics
Search for apps, settings and files
Calendar with reminders in plain words
Clipboard history with pins and search
Quick Controls for sound, brightness, Wi-Fi and Bluetooth
Notifications you can read in full and answer
File shelf to carry files between folders
Screenshots and file conversion
Weather, drives and timer
Screen time that stays on your PC
Optional glass dock with its own Start menu
File preview with the Space key
```

### Screenshots (Desktop)

All ten from `dist\store-pictures`, in order. Captions:

1. `Music in the island, and the optional dock below`
2. `Search finds apps, settings and files as you type`
3. `The optional dock's own Start menu, with the same search`
4. `Quick Controls`
5. `Calendar and reminders`
6. `Clipboard history`
7. `Notifications`
8. `Weather, drives and a timer`
9. `Screenshots and converting files`
10. `Screen time`

### Logos

From `dist\store-art` (`python scripts\pictures.py art`): `poster-1440x2160` as 9:16 poster art,
`box-2160x2160` as 1:1 box art, the three `tile-` ones as display images, `hero-1920x1080` as 16:9
super hero art. Trailers, the Xbox images and the short, voice and sort titles stay empty.

### Search terms (one per box)

```text
island
notch
dock
taskbar
clipboard history
music widget
quick search
```

### Copyright

```text
Based on PixelPerch, © 2026 Rover1218. MIT licence.
```

## Submission options

### Notes for certification

At most 2,000 characters, as far as we know. Everything a reviewer may wonder about is in it.

```text
No account needed. After launch there is a small pill at the top centre of the screen: point at it to open the island. Right-click its icon in the notification area for Settings and Quit.

Dock: OFF by default (Settings, Taskbar). While on, the Windows taskbar is hidden and the Windows key opens the dock's Start menu. Switching it off, quitting or uninstalling brings the taskbar back; a helper process does so after a crash. No Windows files are changed.

Quick Controls: tiles change the Windows switch of the same name, only on a click. Night light, nearby sharing, energy saver, airplane mode and mono audio have no public API; the app sets what Windows' own switch sets. If you object, we can open Windows Settings instead.

Wi-Fi: joins the network the user clicks (Native Wifi API). A typed password goes to Windows, never kept or logged. Windows may ask for location access for the list; no location is used.

Notifications: shown via UserNotificationListener, if allowed. Buttons and sender pictures, which the API lacks, are read (read-only) from Windows' own notification file. The user's answer goes to the app via INotificationActivationCallback, or by pressing that button on Windows' notification through UI Automation. Hiding Windows' banners is OFF by default (Settings, Notifications).

WhatsApp calls: only while the user's WhatsApp for Windows rings or is in a call, its call window is read through UI Automation to show the caller and buttons, pressed only on a click. Calling back from a message presses the call button in that chat. Messages in WhatsApp's window are never read. Not needed for testing.

Startup: the manifest's startupTask, with a switch in Settings, General. Data stays in the package's local folder. Updates only from the Store.

Keys: Alt+Space search, Ctrl+Print Screen screenshot (both can be changed), Space on a file in File Explorer: preview.
```

### Restricted capabilities: runFullTrust

```text
Skerrin is a Win32 desktop app written in Rust and packaged as MSIX, so it needs full trust to run at all. It uses it to draw an always-on-top window at the top of the screen, for global hotkeys, the clipboard history, starting the user's apps from search, volume and brightness, joining Wi-Fi networks, showing and answering notifications and calls, converting files the user picks, and the optional dock with its Start menu and live window previews. It never asks for administrator rights.
```

## Afterwards

Click **Submit for certification**. Microsoft answers by mail, as a rule within a
few days. Nothing is taken out beforehand: the owner wants the
Store's copy to have every feature. If they object to one, ask the owner; a tile in Quick Controls can open
Windows' Settings instead.
