# pixelpouch

<img src="assets/logo.svg" alt="pixelpouch logo" width="600">

A desktop screenshot capture, library and editor app written in Rust ([egui](https://github.com/emilk/egui) on wgpu).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshot-dark.png">
  <img src="assets/screenshot-light.png" alt="The editor, with a screenshot that has an arrow, text, boxes and a pixelated area on it, its details at the right and the newest screenshots at the bottom">
</picture>

## Installing

Download the installer for your system from the [latest release](https://github.com/sevenam/pixelpouch/releases/latest):

- **Windows** 10 or later: the `.msi`. It installs for you only, so it needs no administrator.
- **macOS** 12 or later: open the `.dmg` and drag PixelPouch to Applications.
- **Linux** (x64, from Ubuntu 24.04, Debian 13 or Fedora 40): the `.deb`, installed with `sudo apt install ./pixelpouch_*.deb`, or the `.AppImage`, which runs as it is after `chmod +x`.

The installers aren't signed yet, so your system warns about them. On Windows choose **More info**, then **Run anyway**. On macOS try to open PixelPouch once, then choose **Open Anyway** under **System Settings › Privacy & Security**.

To check a download, compare it with `SHA256SUMS.txt` in the release (`sha256sum --check --ignore-missing SHA256SUMS.txt`).

PixelPouch asks GitHub once a day whether there is a newer version and then shows a link to it at the top of the window. It sends nothing about you or your screenshots, and can be turned off under **Settings › About**.

## When something goes wrong

PixelPouch keeps a log of what it did, also of crashes. **Settings › About › Open log folder** shows it:

- **Windows:** `%LOCALAPPDATA%\PixelPouch\data\logs`
- **macOS:** `~/Library/Application Support/PixelPouch/logs`
- **Linux:** `~/.local/share/pixelpouch/logs`

`pixelpouch.log` is the newest file. There are at most three, of up to 1 MB each. When you [report a problem](https://github.com/sevenam/pixelpouch/issues), adding it helps. Nothing is sent by itself, and the log has no window titles, text from screenshots or names of image files, but it does have the paths of your library and settings folders, which can contain your user name.

A crash inside a graphics driver or another part of the system isn't in the log itself; it then ends without the line `ended`.

## Workspace layout

| Crate | Purpose |
| --- | --- |
| `pixelpouch-core` | Shared types, configuration and error type |
| `pixelpouch-capture` | Screen capture |
| `pixelpouch-cursor` | What the mouse cursor looks like, to draw it into captures |
| `pixelpouch-cloak` | Keeps new windows out of sight on Windows until they are painted |
| `pixelpouch-library` | Screenshot library / storage |
| `pixelpouch-record` | Recording the screen to a video |
| `pixelpouch-video` | Size, length, pictures and sound of videos in the library, trimming them, and saving them as GIF |
| `pixelpouch-play` | Playing videos: what to show when, and their sound |
| `pixelpouch-clipboard` | Copying to the system clipboard |
| `pixelpouch-editor` | Annotations: model, editing, and the renderer for the screen and copies |
| `pixelpouch-app` | The desktop application binary (`pixelpouch`) |
| `pixelpouch-cli` | Screenshots and recording from the terminal (`pixelpouch-cli`) |

## Building

Install Rust via [rustup](https://rustup.rs). The toolchain is pinned in `rust-toolchain.toml` and is installed automatically on first build.

```sh
cargo run -p pixelpouch-app          # debug build
cargo run -p pixelpouch-app --release
```

### Running

PixelPouch opens in the editor, on the screenshot you viewed last, or else on the newest one. It lives in the system tray (menu bar on macOS): closing the window keeps it running, and **Quit** is in the tray menu. The window is maximized the first time, and after that opens as large as you left it. Captures are started from the tray, the **Capture** button at the top of the window, or global hotkeys (`Ctrl+Shift+4` region, `Ctrl+Shift+5` window, `Ctrl+Shift+3` full screen by default; change them under Settings). Its window hides while you take a capture and comes back the way it was: `Esc` doesn't bring it to the front if it was minimized or behind other windows. Only one PixelPouch runs at a time; launching it again brings the running one to the front.

**Capture last region**, in the tray menu and in the menu of the **Capture** button, captures the same area as the last region again, without selecting it, for several screenshots of the same part of the screen. It can have a hotkey too, which you choose under **Settings › Hotkeys**. PixelPouch remembers the area until you select another one, also after a restart. If there is none yet, or it isn't on the same part of the same monitors any more, you select an area as usual.

To capture something that takes a moment to set up, such as an open menu, choose a delay of 1, 3, 5 or 10 seconds in the menu of the **Capture** button, under **Delay** in the tray menu, or in the settings. It applies to all captures, also those started with a hotkey or `--capture`, until you choose **No delay** again. The **Capture** button shows it meanwhile. PixelPouch hides its window right away and counts down in the bottom right corner of the screen, which isn't in the screenshot. For a region or a window, you select it after that, on the picture taken then. To cancel, click the countdown, start the same capture again, or open PixelPouch. On Wayland the countdown isn't shown. `pixelpouch-cli` has its own `--delay`.

The captured area flashes briefly when a screenshot is taken; turn that off under Settings if you'd rather not have it.

The windows are light or dark like your system. To always have one of the two, choose it under **Settings › Appearance**. Linux doesn't tell PixelPouch which one it uses, so there it is dark unless you choose light.

```sh
pixelpouch                      # open the window (or focus the running one)
pixelpouch --quit               # quit the running one
pixelpouch --hidden             # start in the tray (used for start at login)
pixelpouch --capture region     # or window, fullscreen, last-region; the running instance takes it
pixelpouch --capture-region     # the same, as one flag (also --capture-window, --capture-fullscreen, --capture-last-region)
pixelpouch --capture-record-region  # record a video, or stop recording (also --capture-record-window, --capture-record-fullscreen)
```

### Recording the screen

PixelPouch can also record a video: choose **Record region**, **Record window** or **Record full screen** in the menu of the **Capture** button, or **Record** in the tray menu. Each can have a hotkey, which you choose under **Settings › Hotkeys**.

You select a region or a window as for a screenshot. While it records, a small window in the bottom right corner of the screen shows the time and a **Stop** button. It isn't in the video, and can be dragged out of the way. The hotkeys for recording and **Stop recording** in both menus stop it too. The video then goes into the [library](#videos).

- Videos are MP4 files (H.264; on Linux WebM if there is no encoder for that) with 30 pictures a second. They show the mouse cursor if **Include the mouse cursor** is on in the settings.
- Turn on **Computer sound**, **Microphone** or both in the menu of the **Capture** button or under **Settings › Captures** to have them in the video. Both are off at first. PixelPouch uses the default devices of the system.
- A window is recorded where it is at the start: the video doesn't follow it when it moves, and shows what is put in front of it.
- An area larger than 4096 × 2304 pixels, such as two 4K monitors, is made smaller, as H.264 has no room for more.
- On macOS it takes version 12.3, and version 13 for the computer's sound. macOS asks whether PixelPouch may use the microphone when you first record with it. The Dock icon is gone while it records, as the window with the time could otherwise not show over an app in full screen.
- Before Windows 10 version 2004, the window with the time can't be kept out of the video.
- The "N" editions of Windows need the Media Feature Pack, from the optional features in the Windows settings.
- On Linux it takes GStreamer with its base, good and ugly plugins, which the `.deb` recommends (`sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly`). Sound comes from PipeWire, and is AAC with `gstreamer1.0-libav` or the bad plugins, or else MP3 in the MP4 files.
- X11 can't leave the window with the time out of the video, so it goes to a corner outside of what is recorded. If there is none, as with the full screen of a single monitor, it isn't shown and you stop with the tray menu or the hotkey. Without a tray it stays, and is in the video.
- On Wayland it works a little differently, see [below](#wayland).
- `pixelpouch-cli` can [record from the terminal](#recording-from-the-terminal).

### Screenshots from the terminal

`pixelpouch-cli` takes a screenshot, saves it to the library and prints its path. PixelPouch doesn't have to be running; if it is, it shows the new screenshot right away.

It comes with PixelPouch, from the first version after 0.1.0:

- **Windows, and Linux with the `.deb`:** it is there after installing. Open a new terminal if it isn't found.
- **macOS:** make it available with `sudo mkdir -p /usr/local/bin && sudo ln -s /Applications/PixelPouch.app/Contents/MacOS/pixelpouch-cli /usr/local/bin/`.
- **AppImage:** make a link to it with that name, in a folder that is in your `PATH`: `ln -s "$PWD"/PixelPouch-*.AppImage ~/.local/bin/pixelpouch-cli`.

```sh
pixelpouch-cli full                                  # every monitor
pixelpouch-cli full --monitor 2                      # one, by number or name
pixelpouch-cli monitors                              # list them, with their positions
pixelpouch-cli region                                # select an area by hand
pixelpouch-cli region --rect 100,50,800,600          # x, y, width and height
pixelpouch-cli window                                # the active window
pixelpouch-cli window --window "Release notes"       # one with this in its title, also if others cover it
pixelpouch-cli window --select                       # click one
pixelpouch-cli windows                               # list them, with their numbers
pixelpouch-cli full --output shot.jpg                # to a file instead of the library
pixelpouch-cli full --output - | wl-copy             # the image itself, to another program
pixelpouch-cli window --clipboard                    # also copy it
pixelpouch-cli full --cursor --delay 3               # with the mouse cursor, after 3 seconds
pixelpouch-cli full --json                           # print details as JSON
```

It also suits a shortcut of your window manager, such as this one for Sway and i3:

```
bindsym Print exec pixelpouch-cli region --clipboard
```

`pixelpouch-cli --help` has all options, and `pixelpouch-cli completions bash` (or `zsh`, `fish`, `powershell`, `elvish`) prints a script for completing them, which the `.deb` has set up already.

- It exits with 0 when done, 1 when something went wrong, 2 for wrong arguments, and 3 when you cancelled the selection. Errors go to stderr.
- After `--clipboard`, on Linux a small process stays behind to hand out the picture until you copy something else.
- Selecting by hand happens in PixelPouch, which is started in the tray if it isn't running, and stays there. `Ctrl+C` in the terminal stops it. The screenshot goes only where the command says: without `--clipboard` it isn't copied, and it doesn't open in the editor, whatever the settings say.
- On macOS it is the terminal that needs the permission to record the screen, except for selecting by hand, where it is PixelPouch.
- On Wayland your desktop may ask you first, and a single monitor or a rectangle only works with one monitor connected. There, a window can only be captured with `--select`.

### Recording from the terminal

`pixelpouch-cli record` records a video of the full screen, a region or a window, which you choose as for a screenshot. It records until you press `Ctrl+C`, then saves the video to the library and prints its path.

```sh
pixelpouch-cli record full                           # every monitor, until Ctrl+C
pixelpouch-cli record full --monitor 2 --duration 10 # one, for 10 seconds
pixelpouch-cli record region                         # select an area by hand
pixelpouch-cli record region --rect 100,50,800,600   # x, y, width and height
pixelpouch-cli record window --window "Release notes" # one with this in its title
pixelpouch-cli record window --select                # click one
pixelpouch-cli record full --output demo.mp4         # to a file instead of the library
pixelpouch-cli record full --sound --microphone      # with what the computer plays, and your voice
pixelpouch-cli record stop                           # stop it from another terminal or a script
```

`record stop` waits until the video is saved, so that a script can go on with it. It also makes a single shortcut that starts and stops recording, such as for Sway and i3:

```
bindsym Shift+Print exec pixelpouch-cli record stop || pixelpouch-cli record full
```

- The mouse cursor, the computer's sound and the microphone are in the video if they are on in PixelPouch's settings. `--cursor`, `--sound` and `--microphone` turn them on for one video, and `--no-cursor`, `--no-sound` and `--no-microphone` off. `--delay` and `--json` work as for screenshots.
- Only one recording from the terminal runs at a time. `record stop` doesn't stop one that you started in PixelPouch.
- There is no window with the time. If you select by hand, PixelPouch's own window stays away until the recording ends.
- [What applies to recording in PixelPouch](#recording-the-screen) applies here too: videos are MP4 files, and a window is recorded where it is at the start, with whatever is in front of it.
- If the recording ends early, such as when the disk is full, what there is is saved and its path printed, and the exit code is 1.
- On Windows, stop the recording before you close the terminal's window, or there is no video.
- On macOS the terminal needs the permissions to record the screen and to use the microphone. For selecting by hand PixelPouch needs the first one as well.
- On Wayland your desktop asks what to record, so `--monitor` and `--window` aren't there: use `record full` or `record window --select`. A region needs a single monitor and XWayland.

### Searching the library

The search box above the library (`Ctrl+F`) finds screenshots by their tags, category, app, window title, file name and note as you type. Words match from their beginning (`chro` finds "Chrome"), and `"in quotes"` they match as a phrase. The best matches come first, then the newest.

Filters can be typed, or picked from the **Filter** and **Dates** menus, and combine with words and each other:

| Filter | Finds |
| --- | --- |
| `app:chrome` | captures from an app; with several, from any of them |
| `tag:bug`, `tag:"to do"` | screenshots with a tag; with several, with all of them |
| `category:work` | screenshots in a category; with several, in any of them |
| `is:favourite`, `is:edited` | starred or edited screenshots |
| `after:2026-11-01` | taken on that day or later |
| `before:2026-12` | taken before that day, month or year began |

`app:`, `tag:` and `category:` take the one with exactly that name or, if there is none, those with a word starting with it.

### Editing

Double-click a screenshot in the library, or press `Enter`, to open it in the editor. `Page Up` and `Page Down` step to the ones before and after it, in the order of the library.

The panel at the right shows its details. Its category and tags can be changed there, a note can be written about it (which saves by itself, and isn't on the image or in copies of it), and **Copy text** copies the text in the screenshot, without what was cropped away. **Details** in the toolbar hides the panel.

The strip at the bottom has the 100 newest screenshots, whatever the library is filtered by. Click one to open it, and scroll with the mouse wheel for older ones. **Recent** in the toolbar hides the strip.

Screenshots can be deleted there too: click one, or select several with `Ctrl`+click and `Shift`+click, and press `Delete`, or right-click and choose **Delete…**. PixelPouch asks first. After a click on the image, `Delete` is for the annotations again.

Annotations are objects on top of it: they can be selected, moved, resized, reordered and deleted at any time, also after closing and reopening it. There are arrows, boxes and ellipses (optionally filled, with round corners), lines drawn by hand, highlights, text, and pixelated areas to hide something. How they look is set in the bar below the tools, for the selection and for what is drawn next. What was chosen last is kept for the next screenshot, also after a restart.

A tool stays until another one is chosen, also in the next screenshot, so several things can be drawn in a row. What was drawn last is selected: drag its handles to change it, or press `Esc` or `V` for the select tool to move it. Lines drawn by hand aren't selected, so that the next one can start anywhere. Pasting, duplicating and `Ctrl+A` go to the select tool too.

Every change can be undone (`Ctrl+Z`) and made again (`Ctrl+Y` or `Ctrl+Shift+Z`), up to 500 steps back, until another screenshot is opened or PixelPouch quits. The tools have keys: `V` select, `A` arrow, `B` box, `E` ellipse, `D` draw by hand, `H` highlight, `T` text, `P` pixelate and `C` crop.

Pixelating hides what is under it in thumbnails and copies, but the original file still shows it. For passwords and the like use a filled box: large or simple text can sometimes be guessed from the squares.

With **Text**, click where to write and type; `Enter` starts a new line, and `Esc` or a click elsewhere ends typing. Drag a corner to change the font size, or a side to break lines there. An outline or background keeps text readable on a busy screenshot. Latin, Greek and Cyrillic use a bundled font and look the same on every computer; other scripts and emoji use the fonts of the system. Searching the library finds screenshots by the text written on them.

**Crop** shows only a part of the screenshot. Drag over what to keep, and it is cropped to that when you let go; `Ctrl+Z` takes it back. Choose **Crop** again to see all of the screenshot and change the frame: drag its sides or corners, drag in it to move it, or drag outside it to draw another one. **Whole screenshot** shows all of it again. `Esc` while dragging, or before it, leaves it as it was. Annotations stay where they are, also those outside the frame.

Cropping doesn't change the image file, which **still has what was cropped away**: share a copy of the screenshot, not that file or the library folder, if that part is private. Searching the library doesn't find text that was cropped away. Older versions of PixelPouch can't open the annotations of a cropped screenshot, and show all of it.

Changes save by themselves, next to the screenshot; the image file itself is never changed. Thumbnails and everything that is copied or exported show the annotations and are cropped.

| | |
| --- | --- |
| Click, `Shift`+click, drag over an empty area | Select one, add or remove one, select all in an area |
| Drag; drag a handle | Move; resize |
| `Shift` while drawing or resizing | Keep an arrow to steps of 45°, make a box square or an ellipse round; keep the proportions of a line drawn by hand |
| Double-click or `Enter` on text | Change what it says |
| Arrow keys, with `Shift` | Move by 1 or 10 pixels, also the frame while cropping (then `Enter` crops) |
| `Ctrl+C`, `Ctrl+V` | Copy what is selected, and paste it here or on another screenshot |
| `Ctrl+A`, then `Ctrl+C` | Select the whole screenshot, and copy it with everything on it; with nothing selected, `Ctrl+C` alone does too |
| `Ctrl+D`, `Delete` | Duplicate, delete |
| `Ctrl+S` | Save a copy |
| `Ctrl+]`, `Ctrl+[`, with `Shift` | Bring forward, send backward; all the way to the front or back |
| `Ctrl+A`, `Esc` while cropping | Show the whole screenshot again; leave it as it was |
| `Esc` | Cancel the drag, put the tool away, or deselect |
| Mouse wheel, `+`, `-`, `0`, `1` | Zoom; fit to the window; actual size |
| Double-click on an empty area | Go between actual size and fitting the window |
| `Space`+drag, or drag with the middle button | Pan |
| `Page Up`, `Page Down`, `Home`, `End` | Previous, next, first and last screenshot; with nothing selected, also the left and right arrow keys |
| `F`, `I` | Add to or remove from favourites; show or hide the details |
| `Ctrl+Shift+C` | Copy the text in the screenshot |

### Copying and exporting

`Ctrl+C` in the library, or the **Copy** button in the editor, copies the screenshot with its annotations and as it is cropped, at its full resolution, to paste into any app. `Ctrl+C` in the editor does the same unless some annotations are selected: then it copies those, to paste in the editor. The other ways are in the editor's **Export** menu and the library's context menu:

- **Save as…** (`Ctrl+S`) saves a copy as PNG, JPEG or WebP. With several screenshots selected in the library, it asks for a folder and uses the format from the settings.
- **Copy as file** is for pasting into a folder, or into an app that takes files. Copying several screenshots at once always does this.
- **Copy path** copies where that file is, as text.
- **Drag out** in the editor (Windows and macOS): drag from that button into another app or a folder.

As the file in the library doesn't have the annotations and isn't cropped, an annotated or cropped screenshot is copied to a file in PixelPouch's cache folder for this. Those copies are removed when PixelPouch starts, once they are a week old. Any other screenshot is copied as the file in the library itself.

### The library folder

Screenshots are ordinary image files in the library folder (**Settings › Library**), so you can work with them outside PixelPouch too. PNG, JPEG and WebP images that are added, renamed, changed or removed there show up in the library by themselves; on network drives that don't report changes, use **Rescan**. So do MP4 and WebM videos; see [below](#videos).

- **Moving:** pick another folder under **Change folder…** to move the library there, or to switch to one without moving anything. The originals are removed only after everything was copied and checked, so a move that fails or is cancelled leaves the library as it was.
- **Importing:** **Import folder…** copies the images and videos in a folder into the library and leaves out those it has already.
- **Deleting** moves files to the trash or Recycle Bin. **Undo** (`Ctrl+Z`) brings back what was deleted last.
- **Unplugged drives:** if the folder is gone, PixelPouch waits for it to come back instead of starting an empty library. Captures taken meanwhile are saved then, as long as you don't quit.
- **Backups:** each image has a `.json` file next to it with its tags, category, note, annotations, crop and how it was captured. Keep them together: with these files and `.pixelpouch/labels.json`, the index can be made again (**Rebuild index…**, or automatically if it is missing).

### Videos

MP4 and WebM videos in the library folder are in the library too, marked with their length. They can have a category, tags and a star, are searched like screenshots, and are copied, saved and deleted the same way. Apart from [trimming](#trimming-a-video) they can't be edited, and text in them isn't read.

`Enter` or a double-click plays a video in the editor. Below it are play and pause, a timeline to click or drag, and the volume, which PixelPouch remembers. On the right you can write a note, as for screenshots. **Open in another player** in the toolbar and in the context menu starts your system's video player instead.

| Key | |
| --- | --- |
| `Space` | Play or pause |
| `←` / `→` | 5 seconds back or forward |
| `M` | Sound off or on |
| `Page Up` / `Page Down` | Previous or next in the library |

#### Trimming a video

**Trim…** in the toolbar of the editor and in the context menu of a video cuts off its start and end, such as the seconds before you begin and those until you reach **Stop**. Two pictures show where it will start and end; drag the sliders below them, or click a time to type one.

The result is a new video in the library, next to the original and with its category, tags and note. The original stays as it is until you delete it. The new video is encoded again, so it starts and ends exactly where you chose, and has nothing in it of what was cut off.

#### Saving a video as a GIF

**Save as GIF…** in the context menu of a video makes a GIF of it, or of a part, for places that don't take videos. Two pictures show where the part starts and ends. Choose how large the GIF should be and how many pictures a second it has: 800 pixels wide and 10 a second at first, and after that what you chose last. The file is saved where you say, not in the library, and has no sound.

GIFs are much larger than videos if a lot moves in them. As only what changes is stored, one of a window where little happens stays small. PixelPouch warns before it makes one that may become large, and shows the size so far while it does, so that you can cancel. A GIF has at most 256 colours for what changes from one picture to the next, so photos and films in it look a little coarser.

#### What the system has to be able to do

The thumbnails of videos are made by the system, which also reads the videos to play them, to trim them and for GIFs. Where it can't decode a video, there is a film icon instead, and PixelPouch can't play it, trim it or make a GIF of it: on macOS that is so for WebM, on Windows for formats without an installed codec, and on Linux without the program `ffmpeg` (package `ffmpeg`), which the `.deb` recommends. Sound on Linux takes PipeWire; without it videos play silently.

### macOS permission

macOS only lets apps take screenshots that you have allowed to record the screen. PixelPouch explains this when it first starts, and opens the right list for you: **System Settings › Privacy & Security › Screen & System Audio Recording** (**Screen Recording** on older versions). Turn on PixelPouch there and let it restart, as macOS only gives the permission to newly started apps. Without it PixelPouch takes no screenshots, rather than ones without any windows.

- **After an update** you have to allow it again, because the app isn't signed yet and macOS takes each version for another app. If PixelPouch is still in the list and turned on, remove it with the minus button first.
- **Now and then** newer versions of macOS ask whether PixelPouch may keep recording the screen.
- **Nothing else** is needed: finding windows and the global hotkeys work without the Accessibility permission.

### Wayland

Wayland doesn't let apps read the screen or see other windows, so in a Wayland session (detected from `XDG_SESSION_TYPE` / `WAYLAND_DISPLAY`) PixelPouch goes through the [desktop portal](https://flatpak.github.io/xdg-desktop-portal/). This needs `xdg-desktop-portal` with a backend for your desktop (`xdg-desktop-portal-gnome`, `xdg-desktop-portal-kde`, …), which GNOME and KDE Plasma install by default.

- **Region:** with one monitor, PixelPouch takes a screenshot through the portal and shows its own selection overlay on it, as on X11. With several monitors it can't tell how they are laid out in the portal's image, so it opens your desktop's screenshot UI to pick the area instead.
- **Last region:** with one monitor it works as elsewhere. With several, PixelPouch doesn't know where the area was that you picked in the desktop's screenshot UI, so you pick it again each time. The hotkey has no key at first: set one in your desktop's keyboard settings.
- **Window:** always uses the desktop's screenshot UI (its window picker where it has one). Hover-to-pick isn't possible, and the capture doesn't record the window's title or app.
- **Full screen:** one screenshot of every monitor, without any UI.
- **Recording:** your desktop asks each time what to share, and shows how to stop it, so PixelPouch's own window with the time isn't there. A window is recorded by itself: the video follows it and doesn't show what is in front of it. If it grows, the video shows as much of it as at the start. **Record region** needs a single monitor and XWayland. This also takes PipeWire, which desktops with Wayland come with.
- **Permission:** GNOME asks once whether PixelPouch may take screenshots.
- **Hotkeys:** registered with your desktop through the GlobalShortcuts portal (GNOME 48+, KDE Plasma 5.27+). The desktop may ask you to confirm them the first time, and owns them from then on: change them in your desktop's keyboard settings, not in PixelPouch. Where the portal is missing, PixelPouch falls back to X11 key grabs, which only fire while an X11 app has focus; bind `pixelpouch --capture-region` (or `--capture-window`, `--capture-fullscreen`, `--capture-last-region`) to a shortcut in your desktop settings instead.
- **The main window** can't hide itself on Wayland, so it minimizes instead (when you close it, start with `--hidden`, or take a capture) and can't bring itself back: after a capture it asks for attention, and you can open it from the tray or the taskbar.
- The mouse cursor is never in the picture, since the portal doesn't offer it. The flash after a capture only appears when PixelPouch's own overlay was used; otherwise it is up to your desktop.

### Windows dependencies

Rust on Windows links with the MSVC linker (`link.exe`), which comes with the Visual Studio Build Tools. Without it the build fails with `error: linker 'link.exe' not found` or `error linking with link.exe`. Install the tools, and Rust if needed, with winget:

```powershell
winget install --id Microsoft.VisualStudio.BuildTools --override "--passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install Rustlang.Rustup
```

Keep the `--override`: it adds the C++ build tools workload, which has the MSVC compiler and linker and the Windows SDK. Without it, winget installs only the Visual Studio Installer. Open a new terminal afterwards so the PATH change takes effect.

If linking still fails:

- **Wrong `link.exe`:** Git Bash and MSYS2 have their own `link` command, which can come first on the PATH. `where.exe link` should list a path under `...\VC\Tools\MSVC\...\bin\Hostx64\x64\`. If it doesn't, build from PowerShell or the Developer PowerShell for VS instead.
- **`LNK1104: cannot open file ...pixelpouch.exe`:** PixelPouch is still running in the tray and Windows has locked the file. Quit it from the tray menu and build again.

### Linux dependencies

Debian/Ubuntu:

```sh
sudo apt install libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev \
  libxcb1-dev libxcb-randr0-dev libpipewire-0.3-dev libclang-dev libgbm-dev libegl1-mesa-dev libdrm-dev
```

To find screenshots by the text in them on Linux, PixelPouch uses Tesseract if it is installed (`sudo apt install tesseract-ocr`, plus e.g. `tesseract-ocr-deu` for other languages). Windows and macOS have text recognition built in.

## Checks

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

## Releases

Merging a new version in `Cargo.toml` tags it, builds the installers and publishes them; see [packaging/README.md](packaging/README.md).

## Conventions

- Libraries return typed errors via `thiserror` (`pixelpouch_core::Error`); the binary uses `anyhow`.
- User settings are TOML in the platform config directory (`%APPDATA%\PixelPouch\config\settings.toml`, `~/Library/Application Support/PixelPouch/settings.toml`, `~/.config/pixelpouch/settings.toml`). A corrupt file is moved to `settings.toml.bak` and defaults are used.
- The library keeps its index and a thumbnail cache in `.pixelpouch/` inside the library folder. Thumbnails (`.pixelpouch/thumbs/`) are made on capture and on demand; deleting that folder is safe, they are made again as needed.
- Logging uses `tracing`, to stderr and to [a file](#when-something-goes-wrong); set `RUST_LOG` (e.g. `RUST_LOG=debug`) to change verbosity of both. Never log window titles, text or names of image files above the debug level. At that level the log does have them.
- Rendering uses wgpu with DX12 on Windows (for fast startup). Set `WGPU_BACKEND` (e.g. `vulkan`, `gl`) to override.

## License

MIT — see [LICENSE](LICENSE). The icons are from [Lucide](https://lucide.dev). The licences of the bundled icons and fonts are in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).
