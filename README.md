# tabrip

tabrip is a small Windows app that downloads videos with yt-dlp. It finds the video page that is open in your browser, and you download the video with one click.

## Status

This version is a design preview. Tab detection is real. Downloads are simulated.

## How tab detection works

- The app looks at the browser window that you used last. It does not look at minimized windows.
- The app reads the address bar through Windows UI Automation. You do not install a browser extension.
- The app sees only the active tab of that window.
- The app does not store or send the address.

The app looks for Chrome, Edge, Firefox, Brave, Vivaldi, Opera, Zen and Chromium.

## Settings

The app saves your settings in `%APPDATA%\tabrip\settings.json`. To go back to the first settings, use **Reset all settings** in the Settings tab.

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
