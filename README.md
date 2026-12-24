# tabrip

tabrip is a small Windows app that downloads videos with yt-dlp. It finds the video page that is open in your browser, and you download the video with one click.

## First start

The app needs yt-dlp, ffmpeg and Deno. If one is missing, the app downloads it from the official GitHub releases (275 MB in total) to `%LOCALAPPDATA%\tabrip\tools`. Downloads start when this is complete.

## Playlists

1. Open a playlist in your browser, or paste its link.
2. Click **Playlist** or **Choose videos**.
3. Choose the videos. Videos that are in the save folder already are not selected.
4. Click **Download**.

If a page is not a known video page, the app looks for videos on that page and shows them in the same list.

## Preview

For each YouTube video that you open, the app gets the thumbnail and the length from YouTube. To stop this, turn off **Preview of the open video** in Settings.

## Advanced mode

Turn on **Advanced mode** in Settings to set the codec, file type, resolution, frame rate, speed limit, Firefox sign-in and other yt-dlp options. These settings have no effect while the mode is off.

## Shortcuts

| Keys | Result |
| --- | --- |
| Ctrl+D | Download the video in the open tab |
| Ctrl+V | Paste a link |
| Ctrl+O | Open the save folder |
| Ctrl+1 to Ctrl+4 | Go to a tab |

## Limits

- The app reads the first 2000 videos of a playlist.
- The preview is for YouTube only.
- When you close the app, active downloads pause. To continue, open the Queue tab and resume them.

## How tab detection works

- The app looks at the browser window that you used last. It does not look at minimized windows.
- The app reads the address bar through Windows UI Automation. You do not install a browser extension.
- The app sees only the active tab of that window.
- The app sends the address only to yt-dlp, when you start a download or open a list. For the preview, it sends the video ID to YouTube.

The app looks for Firefox, Chrome, Edge, Brave, Vivaldi, Opera, Zen, Arc and similar browsers. Only Firefox was examined on a real computer.

## Settings

The app saves your settings and your queue in `%APPDATA%\tabrip`. To go back to the first settings, use **Reset all settings** in the Settings tab.

## Build

Install Rust, then run this command:

    cargo build --release

To show a sample video page, run this command:

    cargo run -- --sample

## Test

    cargo test

## Licenses of included files

- Icons: Lucide, ISC license. Refer to `ui/icons/LICENSE`.
- Font: Inter, SIL Open Font License. Refer to `ui/fonts/LICENSE.txt`.
