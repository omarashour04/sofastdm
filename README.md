<img src="app/icons/icon.png" width="96" alt="Zip, the sofastdm hare">

# sofastdm

A fast download manager for Windows: a Rust desktop app plus a Chrome extension.

## Use it

1. Build the app (see below) and open `sofastdm.exe`. Closing the window keeps it running by the clock; right-click its icon there to quit.
2. In Chrome, open `chrome://extensions`, turn on **Developer mode**, choose **Load unpacked** and pick the
   `extension` folder.
3. In the app, open **Settings** and turn on **Start with Windows**, so Chrome downloads always reach it.

Chrome keeps a download itself when the file is under 1 MB, in an Incognito window, or when sofastdm isn't
running or can't fetch the file (for example, some downloads that a site creates from a form).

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
| `core/` | Engine, queue, and the local bridge for the extension. No interface code |
| `app/` | The window (Tauri; the page is in `app/ui/`) |
| `tools/` | Script that draws the logo and icons |
| `extension/` | Chrome extension. `ID.txt` must match the `key` in `manifest.json` |

The list is saved in `%LOCALAPPDATA%\sofastdm\downloads.json`. Cookies in it are encrypted with your Windows account.

## Build and test

```powershell
cargo test --release -p sofastdm-core
cargo build --release -p sofastdm
```

The app is then `target\release\sofastdm.exe`.
Set `SOFASTDM_DATA` to a folder and `SOFASTDM_PORT` to a free port to run a second, separate copy for testing.
`python tools/icons.py` redraws the icons.

## License

MIT, see `LICENSE`.
