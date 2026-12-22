<img src="app/icons/icon.png" width="96" alt="Zip, the sofastdm hare">

# sofastdm

A fast download manager for Windows: a Rust desktop app plus a Chrome extension.

## Use it

1. Download `sofastdm-Setup-<version>.exe` from the [latest release](https://github.com/omarashour04/sofastdm/releases/latest) and run it. It can add desktop and Start menu shortcuts, and open the app when the PC starts.
   Closing the window keeps it running by the clock; right-click its icon there to quit.
2. In Chrome, open `chrome://extensions`, turn on **Developer mode**, choose **Load unpacked** and pick the
   `extension` folder. Setup puts it in `%LOCALAPPDATA%\Programs\sofastdm\extension`.
3. Keep it opening with Windows, so Chrome downloads always reach it. Setup offers this, and so does **Settings** in the app.

Chrome keeps a download itself when the file is under 1 MB, in an Incognito window, or when sofastdm isn't
running or can't fetch the file (for example, some downloads that a site creates from a form).

### Videos

Start a video, click the sofastdm button in Chrome, choose a quality and press **Download video**. It saves plain
video files and streams (HLS), and joins picture and sound into one MP4 without re-encoding.

It can't save YouTube, copy-protected videos (Netflix and similar), live streams that are still running, or sites that
only use another streaming format (DASH). Save only videos you own or are allowed to keep.

### Send to phone

Press **Send to phone** on a finished download and scan the code. The phone must be on the same network. The link leads
to that one file and works for 30 minutes. It is plain HTTP, so use it on networks you trust.

### AI apps (MCP)

Claude, Cursor, VS Code and other apps that support MCP can start, list, pause and resume downloads. They can't delete
anything. Copy the exact settings from **Settings > Let AI apps download with sofastdm**; they look like this:

```json
{ "mcpServers": { "sofastdm": { "command": "C:\\path\\to\\sofastdm.exe", "args": ["--mcp"] } } }
```

## How it is fast

- Each file is split over up to 16 connections (32 at most, in Settings).
- When a connection finishes, it takes half of the largest piece still in progress, so none sit idle.
- HTTP/1.1 on purpose: HTTP/2 would put every piece through a single connection.
- If a server refuses some connections, the download carries on with those it accepts.
- Files are created sparse, so Windows doesn't fill them with zeros first.

It can't go faster than your internet line. It helps when a server limits the speed of each connection.

## Layout

| Folder | What it is |
|---|---|
| `core/` | Engine, queue, video streams, Send to phone, MCP, and the local bridge for the extension. No interface code |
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
