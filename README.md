# tabrip

tabrip is a small Windows app that downloads videos with yt-dlp. It finds the video page that is open in your browser, and you download the video with one click.

## First start

The app needs yt-dlp, ffmpeg and Deno. If one is missing, the app downloads it from the official GitHub releases (275 MB in total) to `%LOCALAPPDATA%\tabrip\tools`. Downloads start when this is complete.

## Install

Run `tabrip-setup.exe`. It installs the app for your user only. You can also run `tabrip.exe` without an installation.

The files are not signed, so Windows can show a warning.

## Formats

| Format | Result |
| --- | --- |
| Best | The best video that the site has |
| 1080p | An MP4 file that plays on most devices |
| Audio | A sound file. Choose the quality next to the Download button |
| Music | A video with the cover, the title and bars that follow the sound |

A higher audio quality than the site has is not possible.

For Music, choose the style (Bars or Ring) and the shape (Wide or Phone) in Settings.

## Faster downloads

- Press **Ctrl+Alt+D** in any window to download the open tab. You can change these keys in Settings.
- Copy a video link. The app then asks if you want to download it.
- Drag a link onto the window.
- Use the mini mode: a small window with one button.
- Turn on **Keep running when closed** to keep the app next to the clock.

If you already have a video, the app tells you before it downloads the video again.

## Exactly what you want

This tab has more choices for one download: a part of the video, a maximum file size, GIF, chapters, subtitles, a text transcript, and the parts that SponsorBlock removes. You can save your choices as a preset.

## Editor

1. Drop a video on the window, or click the scissors next to a finished download.
2. Move the two handles to select a part.
3. Choose **Keep** or **Remove**.
4. Click **Save a new file**. The original file does not change.

The editor plays 2 minutes at most.

## Songs

This tab finds the name of the music in a video. It does not download the video.

1. Open a video in your browser, or paste its link in the tab.
2. Click the time bar where the music plays. Click **Play** to listen.
3. Click **Find the song**.

If the site names the song, the app shows that name immediately.

The app makes a fingerprint of 12 seconds of sound on your computer and sends only the fingerprint to Shazam. Shazam has no official service for this, so the search can stop at any time. Live videos do not work.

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
| Ctrl+M | Turn the mini mode on or off |
| Ctrl+1 to Ctrl+7 | Go to a tab |

## Limits

- The app reads the first 2000 videos of a playlist.
- The preview is for YouTube only.
- The app cannot download all open tabs at once. Browsers show only the address of the active tab.
- The app is in English, Spanish and French. A native speaker did not check the Spanish and French texts yet.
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

## Make the installer

Install NSIS, then run this command:

    makensis -DEXE=<full path to tabrip.exe> -DVERSION=0.5.0 -DOUT=tabrip-setup.exe installer/tabrip.nsi

For the app update, publish a GitHub release with the tag `v0.5.0` and the file `tabrip.exe`. The app compares the SHA-256 checksum from GitHub with the file.

## Problem reports

The copy button next to a failed download copies a report. The report contains the video link.

## Test

    cargo test

## License

tabrip uses the GNU General Public License, version 3. Refer to `LICENSE`.

- Icons and the arrow of the logo: Lucide, ISC license. Refer to `ui/icons/LICENSE`.
- Song fingerprints: SongRec, GNU GPL 3 or later.
- Font: Inter, SIL Open Font License. Refer to `ui/fonts/LICENSE.txt`.
- All other licenses: refer to `licenses.txt`. The credits page in Settings opens this file, and the installer copies it.

After a change of `Cargo.lock`, make `licenses.txt` again:

    python3 installer/licenses.py
