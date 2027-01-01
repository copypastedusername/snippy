# Snippy

A portable screenshot tool for Windows 10 and 11: one `snippy.exe`, no installer.

- Rectangle, free-form, window and full-screen snips over a frozen copy of the screen, with a
  pixel magnifier and an optional delay; switch with `R`, `F`, `W`, `S` while choosing
- Draw before you keep it: pen, marker, arrows, boxes, text and pixelate right on the selection
- Read text and QR codes: press `T` and the text in the area goes to the clipboard; the editor and
  a recent snip's right-click menu (Quick actions) read them too
- Google Lens Web Search: click **Web Search** or press `P` in the overlay, or use **Quick actions → Web Search** on any recent snip
- Colour picker: press `C` to copy the colour under the pointer as hex, with RGB and HSL shown
- Can take over **Win+Shift+S** and **Print Screen** from the built-in Snipping Tool
- Saves PNG or JPEG, copies to the clipboard, keeps a list of recent snips
- A short preview after each snip (3, 5 or 10 seconds, or off), or Windows notifications instead
- An editor: pen, highlighter, arrows, lines, shapes, text with live outline and custom outline
  colour, emoji, pixelate, crop, `Alt`/`Ctrl` drag-move and arrow-key nudge
- Text recognition with the OCR engine built into Windows; nothing is downloaded
- Updates itself from signed releases of this repository
- About 5.5 MB, one file
- Dark theme, tray icon, built-in 48 kHz stereo snip sound presets, remembers where its window was
  (centred again when that screen is gone)

<p align="center">
  <img src="docs/screenshots/main.png" width="49%" alt="Snippy's main window with recent snips">
  <img src="docs/screenshots/settings.png" width="49%" alt="Snippy's settings">
</p>

![The snip overlay: the mode bar on top, a selection with Draw on and its tool bar, a pen line, a box, an arrow and a pixelated part](docs/screenshots/overlay.png)

![The editor with a highlight, a frame, an arrow, a caption and emoji on a code screenshot](docs/screenshots/editor.png)

## Why Snippy

- **Private by default — no third-party image hosts.** Snips stay on your PC and in your
  clipboard unless you explicitly trigger **Web Search (`P`)**. Even then, the image is sent
  directly from your own browser through a one-shot in-memory loopback handoff: no public image
  links, no temp files, no account, and no telemetry.
- **Portable, tiny, and reliable.** One ~5.5 MB exe with zero installer and instant capture: a
  low-level `Win+Shift+S` hook freezes the screen in milliseconds on both Windows 10 and 11, frames
  travel through WebView2 `SharedBuffer` without IPC copies, invisible staging prevents the black
  flash after display sleep, and shell-ready startup plus automatic WebView2 retry keep elevated
  passwordless auto-logon starts reliable.
- **Everything in one overlay.** Switch modes (`R`/`F`/`W`/`S`), draw annotations inline (`D`),
  launch **Web Search** (`P`), read dual-script text (English + Cyrillic) and decode QR codes with
  one-click **Open link** (`T`), copy colours (`C`), and snap to edges or UI controls (`Alt`) —
  all independent of keyboard layout.
- **Editor & Quick actions built for speed.** Vector marks stay editable until export, text shows
  its outline live while typing with a custom outline colour, `Alt`/`Ctrl` drags any placed element
  without switching tools, the high-contrast `#RRGGBB` pill plus expanding oval swatch make the
  active colour unmistakable at a glance, and right-clicking a recent snip runs **Quick actions**
  (`Scan QR code`, `Scan for text`, `Web Search`) without opening the editor.

| Feature | Snippy | Windows Snipping Tool | ShareX | Lightshot | Snipaste |
|---|---|---|---|---|---|
| Portable single file | **~5.5 MB exe** | Built-in UWP | Large installer / suite | Small installer | Zip / installer |
| 100% local (no uploads / accounts) | **Yes** (optional `P` Web Search) | Yes | Optional uploaders | Upload sends publicly | Yes |
| Instant `Win+Shift+S` takeover (Win 10 & 11) | **Yes** | Native | Hotkey only | Hotkey only | Hotkey only |
| Draw before saving (in overlay) | **Yes** | No | Yes | Yes | Yes |
| Edge & UI control snapping (`Alt`) | **Yes** | No | Yes | No | Yes |
| Offline OCR (dual-script safe) | **Yes** | Single-engine | Extra / online / OCR | No | No (Pro / OCR plug-in) |
| Built-in QR decode + Open link | **Yes** | Limited (newer Win 11) | Separate tool | No | No |
| Google Lens search (`P`) | **Yes (built-in, private)** | No | Via public host + URL | Via public upload | No |
| Quick actions on recent snips (OCR / QR / Web Search) | **Yes** | No | Partial | No | No |
| Colour picker in overlay (`C`) | **Yes (HEX/RGB/HSL)** | No | Separate tool | No | Yes |
| Live text outline + custom outline colour | **Yes** | Basic | Basic | No | Basic |
| Move any placed mark with `Alt`/`Ctrl` | **Yes** | No | Select tool | Limited | Limited |
| Non-Latin keyboard shortcut layout support | **Yes** | Partial | Manual | Partial | Partial |
| Silent elevated mode for games / admin apps | **Yes** | No | Task option | No | Task option |
| Signed portable self-updates | **Yes (minisign)** | Microsoft Store | Installer / winget | Manual | Manual |

## Download

Get `snippy.exe` from the [latest release](https://github.com/copypastedusername/snippy/releases/latest), put it anywhere and run it.

It needs the Microsoft Edge WebView2 Runtime. Windows 11 has it and Windows 10 usually gets it with
Edge; on a trimmed Windows without it, Snippy says so and links to Microsoft's download page.

Settings live in `%APPDATA%\Snippy`, so they survive replacing or moving the exe. "Start with
Windows" remembers the exe's current path: after moving the exe, turn that option off and on again.

## Using Snippy

| Snip | Default hotkey |
|---|---|
| Rectangle | `Ctrl+Alt+S` |
| Free-form | `Ctrl+Alt+D` |
| Window | `Ctrl+Alt+W` |
| Full screen | `Ctrl+Alt+F` |

Hotkeys can be changed in Settings. A hotkey needs Ctrl, Shift or Alt, except F1–F24, Print Screen,
Pause and Scroll Lock, which may be used alone.

While choosing an area, `R`, `F`, `W` and `S` (or `1`–`4`) switch between rectangle (region),
free-form, window and full-screen; the keys work in any keyboard layout. `C` copies the colour under
the pointer as hex (the preview shows RGB and HSL too). `T` reads the area (the selection, or the
window or screen under the pointer): QR codes are decoded, otherwise the text is recognised, and the
result goes to the clipboard. `P` (or the **Web Search** button in the overlay bar) searches that area with Google Lens: click
**Web Search** or press `P` before selecting and then select normally, or hold a drag and press `P`,
press `Ctrl+A` then `P`, or hover in window/screen mode and press `P` (also works with `Alt` +
hover over a control) and the results open in your default browser — nothing is saved to disk or
copied. `D` turns on **Draw**: a rectangle then stays open after the drag, with
pen `P` (the default), marker `H`, arrow `A`, box `R`, text `T` and pixelate `B` (which blurs the
drawing under it too), `Ctrl+Z` to undo and `Enter`
to keep it with the drawing. The mode bar scales to the monitor (about a third of its width) and
steps aside while `Shift`, `Alt` or `Ctrl` is held. `Ctrl+A` selects the whole monitor in rectangle mode, `Enter` takes the snip, and `Escape` or a
right-click cancels. In window mode, `Tab` and `Shift+Tab` step through windows stacked under the
pointer. While dragging a rectangle:

- `Shift` keeps a proper proportion: the nearest of 1:1, 4:3, 3:2, 16:10, 16:9 and 21:9 (or their
  upright forms), with whole-pixel sides; the size badge names it.
- `Alt` snaps the sides to the nearest edges on screen: window borders, panels, buttons, the edge of
  a picture, including soft and coloured edges and edges that cover only part of a side. The reach
  grows with the display scale (10 px at 100 %), a snapped side is drawn thicker and holds its edge
  until you clearly move away, and sides with no clear edge nearby stay where you put them. The two
  sides at the corner where the drag started look further inward (up to 48 px at 100 %, at most a
  third of the selection), so a drag started just outside an object still finds its top and left
  border.
- `Alt` without dragging highlights what is under the pointer, as ShareX does: the innermost
  control of a window (a button, a panel, a browser's page area), the window's content or the
  whole window. Click (without moving) to snip exactly that rectangle. Apps that draw everything
  themselves (Chrome's tabs, Electron and most modern apps) expose no controls, so there only the
  page area, the content and the window are offered.
- `Alt+Shift` keeps the proportion and snaps the moving corner's sides only to edges that keep it
  exact.

### Win+Shift+S and Print Screen

Settings → Windows shortcuts:

- **Win+Shift+S**: Snippy registers for both `MS-SCREENCLIP` and `MS-SCREENSKETCH` links on Windows
  10 and Windows 11; pick Snippy as the default app for both in Windows Default apps (the settings
  page opens it and shows the steps). While Snippy is running, it also intercepts `Win+Shift+S`
  directly with a keyboard hook (or an ordinary hotkey when Windows leaves it free) so capture
  starts immediately without waiting for Windows' helper launch, and `Win+S` still opens Search.
  The default links ensure Windows never opens the Snipping Tool instead, including when Snippy is
  closed or behind an elevated window. On Windows 10, if the Snipping Tool still opens now and
  then, turn on **Turn off Windows' own Win+Shift+S** and sign out and back in: Windows then leaves
  the key to Snippy (`Win+S` Search turns off with it).
- **Windows' own snipping overlay (Windows 10)**: in the rare case Windows still opens its
  overlay on top of Snippy's, **Turn off** in Settings switches it off (administrator rights are
  asked for once) and **Restore** brings it back. Snippy renames only Windows' overlay program and
  leaves its owner and permissions as Windows set them. A Windows update may bring it back; the
  settings page then says so.
- **Print Screen**: works with Windows 11's "Use the Print Screen key to open screen capture"
  either **on** (no need to turn it off; Snippy intercepts bare Print Screen while running and
  Windows passes it via the default links) or **off** (handled directly as a hotkey or hook).
  `Alt+PrtScn` and `Win+PrtScn` keep working as in Windows.
- **Use only these keys** turns off Snippy's own hotkeys.

### Editor

Open it with Edit in the preview, from a recent snip's context menu, or from a Windows
notification.

| Tool | Key | | Tool | Key |
|---|---|---|---|---|
| Select and move | `V` | | Ellipse | `E` |
| Pen | `P` | | Text | `T` |
| Highlighter | `H` | | Emoji | `M` |
| Arrow | `A` | | Pixelate | `B` |
| Line | `L` | | Crop | `C` |
| Rectangle | `R` | | Find text | `O` |

Shift keeps lines at 45° and shapes square; Outline adds a contrasting edge to arrows, lines,
shapes and text (visible live while typing, with a custom outline colour picker next to the toggle
and one-click **Auto** reset). Hold `Alt` or `Ctrl` in any drawing, text, emoji, or pixelate tool
to drag any placed mark without switching tools, and use the arrow keys (`Shift` for 10 px) to
nudge a selected mark. Shortcuts work on any keyboard layout, and tool settings are remembered.

![Find text marks every word Windows' OCR recognised](docs/screenshots/editor-text.png)

**Find text** reads everything the editor shows, your own marks included: select words with the
mouse and press `Ctrl+C`, or use Copy all text. Languages are the OCR languages installed in
Windows. "Auto" (also used by `T` in the overlay) reads with English and, when one is installed,
a language in another script such as Russian, and takes each line from the engine that suits it:
the Russian engine misreads English (`I` as `l`, `300` as `ЗОО`), and the English one cannot read
Cyrillic. QR codes in the picture are decoded as well, listed first, and included in Copy all text.

A recent snip's right-click menu has **Quick actions**: Scan QR code and Scan for text copy what
they find to the clipboard without opening the editor, and Web Search opens the snip in Google
Lens.

`Ctrl+C` copies the image, `Ctrl+S` saves a copy next to the original, `Ctrl+Shift+S` saves as,
`Ctrl+Z` / `Ctrl+Y` undo and redo, `Ctrl` + mouse wheel zooms.

### Settings worth knowing

| Setting | What it does |
|---|---|
| Run as administrator | Keeps hotkeys working over elevated apps and full-screen games. With "Start with Windows" on, Snippy starts elevated silently; otherwise Windows asks every time. On a standard (non-administrator) account it does not apply: Windows could only elevate Snippy as another account, so Snippy runs normally and never asks. |
| Show preview after capture | How long the preview stays on screen: 3, 5 or 10 seconds, or off. |
| Preview monitor | Which monitor the preview flyout appears on: **Primary monitor** (default) or **Capture monitor** (the display where the snip was taken). |
| Use Windows notifications | Announces snips (and updates) as Windows notifications with Edit / Show in folder buttons. Windows decides how long they stay on screen. |
| File name pattern | Date and time tokens: `%Y` year, `%m` month, `%d` day, `%H` hour, `%M` minute, `%S` second. |
| Sound when snipping | Off by default. Built-in 48 kHz stereo presets: Camera shutter, Tactile snap, Soft pop, Glass chime, Focus lock, and Synth pulse. |
| Check for updates automatically | Checks 20 seconds after start, then every hour (10 minutes after a failed check), and offers a new version the same way snips are announced. A missed offer stays in the tray menu as "Update to Snippy …". |
| Pixel zoom while snipping | Shows the magnifier next to the pointer with its position and colour. Turn it off for a plain crosshair; `C` and `T` work either way. |

The main window reopens where it was last, on the same screen; if that screen is gone, it opens in
the centre.

### Where Snippy keeps things

- `%APPDATA%\Snippy`: `config.json` and `logs`
- `%LOCALAPPDATA%\Snippy`: the WebView2 profile, the window position and the notification icon
- Snips go only to the folder chosen in Settings (by default `Pictures\Snippy`). Deleting a snip
  from Snippy moves it to the Recycle Bin. Removing Snippy's folders resets it and never touches
  saved snips.

## If Snippy does not start

Every launch writes what it is doing to `%APPDATA%\Snippy\logs\startup.log` (or
`%TEMP%\snippy-startup.log` when that folder cannot be written), line by line, so the file shows
the last step reached even when no window appears. Start `snippy.exe --debug` from a command prompt
to watch the same steps live in the console. A crash also writes `crash.log` next to it and shows a
message with the details.

Snippy itself handles the usual causes:

- **No or an old WebView2 Runtime.** Snippy needs Microsoft Edge WebView2 101 or later and offers
  the download page when it is missing or older.
- **A stuck earlier copy.** A new launch is handed to the running Snippy, which confirms it took
  it. If that copy does not confirm within 30 seconds, or is an older version that cannot take it,
  Snippy names the process and offers to close it.
- **Nothing for 30 seconds.** If the windows are not created by then, Snippy reports it instead of
  waiting forever.

If Windows blocks the exe before it runs ("Windows protected your PC"), choose More info → Run
anyway; Windows Security → Protection history shows whether Defender stopped it.

## Updates

Snippy checks the latest release of this repository and offers it whenever its exe differs from
the running one (compared by the SHA-256 that GitHub reports). The version number does not decide:
a fix published under the same number, or a release with a lower number, still reaches everyone.

A release carries `snippy.exe` and `snippy.exe.sig`; the exe is installed only if its signature
matches the key compiled into Snippy, its hash matches the release, and its own version is the one
the release names, so a tampered build is never accepted. Installing renames the running exe to
`snippy.exe.old`, puts the new one in its place and restarts; the new copy deletes the leftover.
If the exe sits in a folder Snippy cannot write to, it says so instead.

## Building from source

Requirements: Windows, a Rust toolchain matching `src-tauri/Cargo.toml`, and Node.js for the Tauri
CLI.

```powershell
npm install
npm run build
```

The result is `src-tauri\target\release\snippy.exe`. `npm run build` runs
`scripts/build-release.ps1`, which also strips the builder's local paths from the exe. The UI in
`ui` is plain HTML, CSS and JavaScript with no build step; Tauri compiles it into the exe.

For development:

```powershell
cd src-tauri
cargo run
```

To keep build output on another drive, set `$env:CARGO_TARGET_DIR` before building.

### Repository layout

| Path | Purpose |
|---|---|
| `src-tauri/src/lib.rs` | Builds the app, owns shared state, registers commands and hotkeys. |
| `src-tauri/src/instances.rs` | One Snippy per session: hands later launches to the running copy, recovers from a stuck one. |
| `src-tauri/src/trace.rs` | The startup trace (`startup.log`, `--debug` console). |
| `src-tauri/src/crash.rs` | Crash and startup-timeout reports. |
| `src-tauri/src/capture.rs` | The snip workflow: grab, overlay handshake, save, copy, announce. |
| `src-tauri/src/screen.rs` | Captures the virtual desktop and lists monitors. |
| `src-tauri/src/winlist.rs` | Lists capturable windows and their bounds. |
| `src-tauri/src/overlay.rs` | Creates and controls the main, overlay and preview windows. |
| `src-tauri/src/placement.rs` | Remembers the main window's position and restores it on the same screen. |
| `src-tauri/src/editor.rs` | Editor window: the open image, export, save and copy. |
| `src-tauri/src/ocr.rs` | Text recognition with the OCR engine built into Windows. |
| `src-tauri/src/imageops.rs` | Crops images and encodes snips and thumbnails. |
| `src-tauri/src/storage.rs` | Saves, scans, validates, opens, reveals and recycles snip files. |
| `src-tauri/src/recents.rs` | Caches the newest snips of the output folder. |
| `src-tauri/src/clipboard.rs` | Copies images to the clipboard. |
| `src-tauri/src/shortcuts.rs` | Registers the global hotkeys. |
| `src-tauri/src/keyhook.rs` | Low-level `Win+Shift+S` hook and clean shutdown unhooking. |
| `src-tauri/src/lens.rs` | Google Lens browser upload handoff. |
| `src-tauri/src/screenclip.rs` | Win+Shift+S / Print Screen integration and Windows' current settings. |
| `src-tauri/src/scan.rs` | QR code decoder (`rqrr` + `rxing` fallback) and URL validation. |
| `src-tauri/src/hidden_window.rs` | Hidden owner window for `OpenClipboard` and `WM_COPYDATA` hand-off. |
| `src-tauri/src/notify.rs` | Windows notifications and the `snippy://` links they open. |
| `src-tauri/src/updater.rs` | Update check, signature and version checks, in-place exe swap. |
| `src-tauri/src/sound.rs` | Optional snip sound. |
| `src-tauri/src/autostart.rs` | The "Start with Windows" logon task. |
| `src-tauri/src/elevation.rs` | Elevation detection and the UAC relaunch. |
| `src-tauri/src/config.rs` | Settings: defaults, validation, load and save. |
| `src-tauri/src/commands.rs` | The commands the UI calls. |
| `src-tauri/src/tray.rs` | Tray icon and menu. |
| `src-tauri/src/winreg.rs` | Small registry helpers (current user only). |
| `src-tauri/icons/icon.png` | Source of the app and tray icon (1024×1024). |
| `ui/index.html`, `ui/scripts/main.js`, `ui/styles/main.css` | Main panel and settings. |
| `ui/overlay.html`, `ui/scripts/overlay.js`, `ui/styles/overlay.css` | The area-selection overlay. |
| `ui/scripts/snap.js` | Rectangle drags: proportions (Shift) and snapping to edges and windows (Alt). |
| `ui/flyout.html`, `ui/scripts/flyout.js`, `ui/styles/flyout.css` | The preview and update offer. |
| `ui/editor.html`, `ui/scripts/editor.js`, `ui/styles/editor.css` | The editor. |
| `ui/styles/theme.css` | Shared colours and controls. |
| `ui/scripts/ui-kit.js` | Icon helper and the context menu. |
| `ui/icons.svg` | UI icons, one `<symbol>` per glyph. |
| `scripts/build-release.ps1` | Release build (`npm run build`). |

UI icons sit on a 20×20 grid with a 1.5 px round stroke; add one as a new `<symbol id="…">` in
`ui/icons.svg` and use it with `<use href="icons.svg#name">` or `spriteIcon(name)`. The 16–64 px
frames of `src-tauri/icons/icon.ico`, `32x32.png` and `Square30x30Logo.png` are drawn separately so
they stay sharp; `npm run tauri -- icon src-tauri/icons/icon.png -o src-tauri/icons` regenerates
every file from `icon.png` and replaces them with scaled-down copies (it also writes `android` and
`ios` folders to delete).

### Security notes

- The UI runs under a strict Content Security Policy: scripts only from the app, no inline scripts,
  images only from the app or `data:` thumbnails.
- File actions from the UI and from `snippy://` links accept only `.png`, `.jpg` and `.jpeg` files
  inside the configured output folder; paths are canonicalised before the check.
- Each window may call only the commands its page uses (`capabilities/*.json`, generated from the
  command list in `src-tauri/build.rs`); pages may listen for the backend's events but not send any.
- Registry writes go to the current user only. "Start with Windows" runs Snippy with the highest
  privileges only when "Run as administrator" is on; the task definition is written to a new file
  that is reopened read-only, checked and kept locked against changes until Task Scheduler has
  read it.
- **Web Search** uses a single-use `127.0.0.1` loopback page with a random 64-hex token, drains full
  request headers with a clean TCP `FIN`, validates the `Host` header, enforces a strict CSP
  (`form-action https://lens.google.com; frame-ancestors 'none'`), sets `no-referrer` and
  `no-store`, keeps the JPEG strictly in memory, and closes the socket immediately after serving the
  page once.
- Updates are verified as described above before anything is replaced.

## Support

Snippy is a free personal project. If it saves you time, you can support the author:

[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/copypastedusername)

## Fonts

Snippy's interface uses [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) (Latin and
Cyrillic, weights 400 to 700), bundled so it works offline and licensed under the SIL Open Font
License 1.1; the licence is in `ui/fonts/OFL.txt`.

## License

Snippy is licensed under the [PolyForm Noncommercial License 1.0.0](LICENSE.md).
