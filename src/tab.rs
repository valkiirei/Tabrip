//! Finds the page that is open in the user's browser. Nothing is stored or sent.

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub title: String,
    pub url: String,
    pub site: String,
    /// The address looks like a video page on a site we know.
    pub is_video: bool,
    /// The address names a list of videos.
    pub is_playlist: bool,
}

impl Tab {
    fn new(window_title: &str, address: &str) -> Option<Self> {
        let url = normalize(address)?;
        let (host, path) = split(&url);
        Some(Tab {
            title: clean_title(window_title),
            site: host.to_string(),
            is_video: is_video(host, path),
            is_playlist: is_playlist(host, path),
            url,
        })
    }
}

/// Browsers hide "https://" in the address bar, and the bar can also hold half-typed text.
pub fn normalize(address: &str) -> Option<String> {
    let address = address.trim();
    let (scheme, rest) = address.split_once("://").unwrap_or(("https", address));
    let host = rest.split(['/', '?', '#']).next()?;
    let host_ok = host.contains('.')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.chars().all(|c| c.is_alphanumeric() || ".-:".contains(c));
    let ok = matches!(scheme, "http" | "https") && host_ok && !rest.contains(char::is_whitespace);
    ok.then(|| format!("{scheme}://{rest}"))
}

fn split(url: &str) -> (&str, &str) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = ["www.", "m."].iter().find_map(|p| host.strip_prefix(p)).unwrap_or(host);
    (host, path)
}

// ponytail: short list of common sites. yt-dlp supports many more, so other pages get "Try this page".
fn is_video(host: &str, path: &str) -> bool {
    let has = |parts: &[&str]| parts.iter().any(|p| path.contains(p));
    match host {
        "youtube.com" | "music.youtube.com" => {
            has(&["/shorts/", "/live/"]) || (path.starts_with("/watch") && has(&["?v=", "&v="]))
        }
        "youtu.be" | "clips.twitch.tv" => path.len() > 1,
        "vimeo.com" => path[1.min(path.len())..].starts_with(|c: char| c.is_ascii_digit()),
        "twitch.tv" => has(&["/videos/", "/clip/"]),
        "tiktok.com" | "dailymotion.com" | "bilibili.com" => has(&["/video/"]),
        "x.com" | "twitter.com" => has(&["/status/"]),
        "instagram.com" => has(&["/reel/", "/p/"]),
        "reddit.com" | "old.reddit.com" => has(&["/comments/"]),
        _ => false,
    }
}

/// (is a video, is a playlist) for an address from `normalize`.
pub fn kind(url: &str) -> (bool, bool) {
    let (host, path) = split(url);
    (is_video(host, path), is_playlist(host, path))
}

fn is_playlist(host: &str, path: &str) -> bool {
    matches!(host, "youtube.com" | "music.youtube.com" | "youtu.be")
        && ["?list=", "&list="].iter().any(|p| path.contains(p))
}

/// "(3) Clip - YouTube - Google Chrome" becomes "Clip".
fn clean_title(title: &str) -> String {
    const SUFFIXES: [&str; 11] = [
        "Google Chrome", "Microsoft Edge", "Mozilla Firefox", "Brave", "Vivaldi", "Opera",
        "Zen Browser", "YouTube", "Vimeo", "Twitch", "Personal",
    ];
    // Edge puts zero-width spaces in its title.
    let title = title.replace('\u{200b}', "");
    let mut t = title.trim();
    while let Some((head, _)) = SUFFIXES
        .iter()
        .find_map(|s| t.strip_suffix(s))
        .and_then(|h| h.trim_end().strip_suffix(['-', '—', '–']).map(|h| (h.trim_end(), ())))
    {
        t = head;
    }
    if let Some((count, rest)) = t.strip_prefix('(').and_then(|r| r.split_once(") ")) {
        if count.chars().all(|c| c.is_ascii_digit() || c == '+') {
            t = rest;
        }
    }
    t.to_string()
}

#[cfg(not(windows))]
pub struct Watcher;

#[cfg(not(windows))]
impl Watcher {
    pub fn new() -> Option<Self> {
        None
    }
    pub fn poll(&mut self) -> Option<Tab> {
        None
    }
}

#[cfg(windows)]
pub use win::Watcher;

#[cfg(windows)]
mod win {
    use super::Tab;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{BOOL, PWSTR};

    const BROWSERS: [&str; 14] = [
        "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "vivaldi.exe", "opera.exe",
        "zen.exe", "chromium.exe", "arc.exe", "librewolf.exe", "waterfox.exe", "floorp.exe",
        "thorium.exe", "helium.exe",
    ];

    struct Seen {
        title: String,
        tab: Option<Tab>,
        /// The address bar. A new read of it is quick, and a new search for it is slow.
        bar: Option<IUIAutomationElement>,
        when: Instant,
        /// How many searches in a row found nothing.
        misses: u32,
    }

    pub struct Watcher {
        uia: IUIAutomation,
        walker: IUIAutomationTreeWalker,
        /// What each browser window showed when it was last read.
        seen: HashMap<isize, Seen>,
    }

    impl Watcher {
        /// Call on the thread that will call `poll`.
        pub fn new() -> Option<Self> {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
                let uia: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
                let walker = uia.ControlViewWalker().ok()?;
                Some(Watcher { uia, walker, seen: HashMap::new() })
            }
        }

        /// Returns the page in the browser window that was used last.
        pub fn poll(&mut self) -> Option<Tab> {
            let mut old = std::mem::take(&mut self.seen);
            for hwnd in windows_front_to_back() {
                let title = window_title(hwnd);
                if title.is_empty() || !is_browser(hwnd) {
                    continue;
                }
                let id = hwnd.0 as isize;
                // The address bar is slow to read, so read it only when the title changes.
                // If there was no address, try again after some seconds, and wait longer each time.
                let fresh = |s: &Seen| {
                    s.title == title && (s.tab.is_some() || s.when.elapsed() < Duration::from_secs(4 << s.misses.min(4)))
                };
                let seen = match old.remove(&id) {
                    Some(s) if fresh(&s) => s,
                    old => {
                        let (bar, misses) = old.map_or((None, 0), |s| (s.bar, if s.title == title { s.misses } else { 0 }));
                        let known = bar.and_then(|b| read(&b, &title).map(|t| (t, b)));
                        let found = known.or_else(|| self.address(hwnd, &title));
                        let misses = if found.is_some() { 0 } else { misses + 1 };
                        let (tab, bar) = found.unzip();
                        Seen { title, tab, bar, when: Instant::now(), misses }
                    }
                };
                let tab = seen.tab.clone();
                self.seen.insert(id, seen);
                if tab.is_some() {
                    return tab;
                }
            }
            None
        }

        fn address(&self, hwnd: HWND, title: &str) -> Option<(Tab, IUIAutomationElement)> {
            unsafe {
                let window = self.uia.ElementFromHandle(hwnd).ok()?;
                // Start below the window. Its siblings are the windows of other programs.
                let mut stack = vec![self.walker.GetFirstChildElement(&window).ok()?];
                // ponytail: 800 elements is a safety limit. Raise it if a window with many buttons fails.
                for _ in 0..800 {
                    let el = stack.pop()?;
                    let kind = el.CurrentControlType().unwrap_or_default();
                    // Skip the page itself and the tab strip. They are large and hold no address bar.
                    if kind == UIA_DocumentControlTypeId || kind == UIA_TabItemControlTypeId {
                        if let Ok(next) = self.walker.GetNextSiblingElement(&el) {
                            stack.push(next);
                        }
                        continue;
                    }
                    // Firefox reports its address bar as a combo box.
                    if kind == UIA_EditControlTypeId || kind == UIA_ComboBoxControlTypeId {
                        if let Some(tab) = read(&el, title) {
                            return Some((tab, el));
                        }
                    }
                    if let Ok(next) = self.walker.GetNextSiblingElement(&el) {
                        stack.push(next);
                    }
                    if let Ok(child) = self.walker.GetFirstChildElement(&el) {
                        stack.push(child);
                    }
                }
                None
            }
        }
    }

    fn read(bar: &IUIAutomationElement, title: &str) -> Option<Tab> {
        let value = unsafe {
            bar.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).and_then(|p| p.CurrentValue())
        };
        Tab::new(title, &value.ok()?.to_string())
    }

    fn windows_front_to_back() -> Vec<HWND> {
        unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
            unsafe {
                let mut cloaked = 0u32;
                let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
                if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && cloaked == 0 {
                    (*(out.0 as *mut Vec<HWND>)).push(hwnd);
                }
            }
            true.into()
        }
        let mut list: Vec<HWND> = Vec::new();
        let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut list as isize)) };
        list
    }

    fn window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    }

    /// Many desktop apps use the same window class as Chrome, so check the program name.
    fn is_browser(hwnd: HWND) -> bool {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let result = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(process);
            let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
            result.is_ok() && BROWSERS.iter().any(|b| path.ends_with(&format!("\\{b}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        for (address, title, want, video) in [
            ("youtube.com/watch?v=abc&t=3s", "(3) Clip - YouTube - Google Chrome", "Clip", true),
            ("https://www.youtube.com/watch?v=abc", "A - B - YouTube — Mozilla Firefox", "A - B", true),
            ("youtube.com/", "YouTube - Google Chrome", "YouTube", false),
            ("youtube.com/watch?list=x&v=abc", "C - YouTube - Personal - Microsoft\u{200b} Edge", "C", true),
            ("vimeo.com/76979871", "Film on Vimeo - Brave", "Film on Vimeo", true),
            ("vimeo.com", "Vimeo - Vivaldi", "Vimeo", false),
            ("example.com/video", "Example - Opera", "Example", false),
        ] {
            let tab = Tab::new(title, address).unwrap();
            assert_eq!((tab.title.as_str(), tab.is_video), (want, video), "{address}");
        }
    }

    #[test]
    fn knows_playlists() {
        assert_eq!(kind("https://www.youtube.com/watch?v=a&list=PL1"), (true, true));
        assert_eq!(kind("https://youtube.com/playlist?list=PL1"), (false, true));
        assert_eq!(kind("https://youtube.com/watch?v=a"), (true, false));
        assert_eq!(kind("https://youtube.com/@channel/videos"), (false, false));
    }

    #[test]
    fn rejects_text_that_is_not_an_address() {
        for a in ["", "cats", "cute cats.mp4 video", "chrome://settings", "file:///C:/a.mp4", "--exec", "-x.com/a b", "a."] {
            assert_eq!(normalize(a), None, "{a}");
        }
    }
}
