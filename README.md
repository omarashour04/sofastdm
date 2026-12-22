<img src="app/icons/icon.png" width="96" alt="Zip, the sofastdm hare">

# sofastdm

A fast download manager for Windows: a Rust desktop app plus a Chrome extension.

## Use it

1. Download `sofastdm-Setup-<version>.exe` from the [latest release](https://github.com/omarashour04/sofastdm/releases/latest) and run it. It can add desktop and Start menu shortcuts, and open the app when the PC starts.
   Closing the window keeps it running by the clock, using about 5 MB of memory; right-click its icon there to quit.
2. In Chrome, open `chrome://extensions`, turn on **Developer mode**, choose **Load unpacked** and pick the
   `extension` folder. Setup puts it in `%LOCALAPPDATA%\Programs\sofastdm\extension`.
3. Keep it opening with Windows, so Chrome downloads always reach it. Setup offers this, and so does **Settings** in the app.

Chrome keeps a download itself when the file is under 1 MB, in an Incognito window, or when sofastdm isn't
running or can't fetch the file (for example, some downloads that a site creates from a form).

### Videos

Start a video, click the sofastdm button in Chrome, choose a quality and press **Download video**. It saves plain
video files and streams (HLS and DASH), and joins picture and sound into one MP4 without re-encoding.

Each video shows its length, longest first, and anything under a minute is marked as a short clip. It can't save YouTube,
copy-protected videos (Netflix and similar), or live streams that are still running. Save only videos you own or are allowed to keep.

### Send to phone

Press **Send to phone** on a finished download and scan the code. The phone must be on the same network. The phone's own
browser does the download, so it goes on with the page closed or the phone locked. The page shows progress, and
**Stop sending** on either side ends it. The link leads to that one file and works for 30 minutes. It is plain HTTP, so use it on networks you trust.

### Torrents

Paste a magnet link, open a `.torrent` file, or drop one on the window. Each torrent gets its own folder. Like every
torrent app, it sends parts to others while it downloads (100 KB/s at most, see Settings), and other people in the
torrent can see your internet address. It stops sending when the download ends. Download only what you are allowed to.

### AI apps (MCP)

Claude, Cursor, VS Code and other apps that support MCP can start, list, pause and resume downloads. They can't delete
anything. Copy the exact settings from **Settings > Let AI apps download with sofastdm**; they look like this:

```json
{ "mcpServers": { "sofastdm": { "command": "C:\\path\\to\\sofastdm.exe", "args": ["--mcp"] } } }
```

## How it is fast

- Each file starts with 4 connections. sofastdm adds more, up to 32, only while that makes it faster, and remembers for a
  day what worked for each site. You can also fix the number in Settings.
- When a connection finishes, it takes half of the largest piece still in progress, so none sit idle.
- HTTP/1.1 on purpose: HTTP/2 would put every piece through a single connection.
- If a server refuses some connections, the download carries on with those it accepts.
- Files are created sparse, so Windows doesn't fill them with zeros first.

It can't go faster than your internet line. It helps when a server limits the speed of each connection.

## Privacy

- Once a day it asks GitHub for the newest version number. You can turn that off in Settings.
- The log (**Logs** in the window) names files and sites, never full links or logins. It stays on your PC.

## Layout

| Folder | What it is |
|---|---|
| `core/` | Engine, queue, video streams, torrents, Send to phone, updates, MCP, and the local bridge for the extension. No interface code |
| `app/` | The window (Tauri; the page is in `app/ui/`) |
| `setup/` | Setup program (Inno Setup) and the script that builds it |
| `tools/` | Script that draws the logo and icons |
| `extension/` | Chrome extension. `ID.txt` must match the `key` in `manifest.json` |

The list is saved in `%LOCALAPPDATA%\sofastdm\downloads.json`. Cookies in it are encrypted with your Windows account.

## Build and test

```powershell
cargo test --release -p sofastdm-core
cargo build --release -p sofastdm
```

The app is then `target\release\sofastdm.exe`. `setup\build-setup.ps1` builds the setup program into `dist\`.
Set `SOFASTDM_DATA` to a folder and `SOFASTDM_PORT` to a free port to run a second, separate copy for testing.
`python tools/icons.py` redraws the icons.

## License

MIT, see `LICENSE`.

<sub>By Whobuiltdis.</sub>
