#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod editor;
mod lang;
mod media;
mod playlist;
mod preview;
mod queue;
mod settings;
mod song;
#[cfg_attr(not(windows), allow(dead_code))]
mod tab;
mod tools;
mod visual;

use queue::{Fix, History, Item, Queue, Video};
use lang::tr;
use slint::winit_030::{WinitWindowAccessor, winit::window::UserAttentionType};
use slint::{ComponentHandle, Model, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::{rc::Rc, thread, time::Duration};

slint::include_modules!();

struct State {
    app: Weak<App>,
    queue: RefCell<Queue>,
    jobs: Rc<VecModel<Job>>,
    toasts: Rc<VecModel<Toast>>,
    next_toast: Cell<i32>,
    timer: Timer,
    watch: Arc<AtomicBool>,
    list: RefCell<List>,
    entries: Rc<VecModel<Entry>>,
    history: RefCell<History>,
    options: Arc<desktop::Options>,
    /// The format that the user chose for each site.
    sites: RefCell<HashMap<String, i32>>,
    exact: RefCell<Target>,
    presets: RefCell<Vec<Preset>>,
    autostart: Cell<bool>,
    preset_names: Rc<VecModel<SharedString>>,
    editor: RefCell<Option<editor::Editor>>,
    song: RefCell<Target>,
    song_source: RefCell<Option<song::Source>>,
    player: RefCell<Option<editor::Editor>>,
    songs: Rc<VecModel<Found>>,
    tray: RefCell<Option<Tray>>,
}

/// The video in the Exact tab or the Songs tab.
#[derive(Default)]
struct Target {
    url: String,
    title: String,
    process: Option<std::process::Child>,
    run: i32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Preset {
    name: String,
    format: i32,
    exact: Exact,
}

/// Small lists that the app keeps next to the settings.
fn read_list<T: Default + serde::de::DeserializeOwned>(name: &str) -> T {
    std::fs::read_to_string(settings::data_dir().join(name)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_list(name: &str, list: &impl serde::Serialize) {
    if let Err(e) = std::fs::write(settings::data_dir().join(name), serde_json::to_string(list).unwrap()) {
        eprintln!("{name} was not saved: {e}");
    }
}

/// The playlist that the user looks at now.
#[derive(Default)]
struct List {
    entries: Vec<playlist::Entry>,
    saved: std::collections::HashSet<String>,
    process: Option<std::process::Child>,
    /// Changes for each playlist, so that late results of an old one are ignored.
    run: i32,
}

impl State {
    fn settings(&self) -> Settings {
        self.app.unwrap().global::<Prefs>().get_s()
    }

    fn store(&self, s: Settings) {
        self.watch.store(s.watch, Relaxed);
        self.options.hotkey.store(s.hotkey, Relaxed);
        self.options.offers.store(s.offers, Relaxed);
        if let Err(e) = settings::save(&s) {
            self.toast("Settings not saved", &e.to_string(), "", true);
        }
        let app = self.app.unwrap();
        let site = app.get_tab().site.to_string();
        if s.sites && !site.is_empty() && self.sites.borrow().get(&site) != Some(&s.preset) {
            self.sites.borrow_mut().insert(site, s.preset);
            write_list("sites.json", &*self.sites.borrow());
        }
        set_language(s.language);
        self.show_tray(s.tray);
        if self.autostart.replace(s.autostart) != s.autostart {
            desktop::autostart(s.autostart);
        }
        app.global::<Prefs>().set_s(s);
    }

    fn show_tray(&self, on: bool) {
        let mut tray = self.tray.borrow_mut();
        if !on {
            *tray = None;
        } else if tray.is_none() {
            let Ok(t) = Tray::new() else { return };
            t.on_open(|| with_state(|s| s.show_window()));
            t.on_download(|| with_state(|s| s.download_from_anywhere()));
            t.on_quit(|| { let _ = slint::quit_event_loop(); });
            let _ = t.show();
            *tray = Some(t);
        }
    }

    fn show_window(self: &Rc<Self>) {
        let app = self.app.unwrap();
        let _ = app.show();
        app.window().set_minimized(false);
        app.window().with_winit_window(|w| w.focus_window());
        self.attach_window();
    }

    /// Settings that belong to the Windows window. A window that was hidden can lose them.
    fn attach_window(self: &Rc<Self>) {
        #[cfg(windows)]
        {
            let app = self.app.clone();
            let _ = slint::spawn_local(async move {
                use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
                use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(w) = app.unwrap().window().winit_window().await {
                    // Windows 11 does not round the corners of a window without a frame unless you ask for it.
                    w.set_corner_preference(CornerPreference::Round);
                    if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                        desktop::accept_drops(h.hwnd.get(), |d| with_state(|s| s.dropped(d)));
                    }
                }
            });
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn dropped(self: &Rc<Self>, d: desktop::Drop) {
        match d {
            desktop::Drop::Over(on) => self.app.unwrap().set_drop(on),
            desktop::Drop::File(f) => self.edit(f),
            desktop::Drop::Link(text) => match tab::normalize(&text) {
                Some(url) => { self.add(&url, &url); }
                None => self.toast("This is not a web link", &text.chars().take(80).collect::<String>(), "", true),
            },
        }
    }

    /// Tells the user in the window, and also through Windows when another window is in front.
    fn tell(&self, title: &str, text: &str, file: &str, url: &str, error: bool) {
        self.toast_with(title, text, file, url, error);
        let seen = self.app.unwrap().window().with_winit_window(|w| w.has_focus()).unwrap_or(false);
        if !seen || self.app.unwrap().get_mini() {
            desktop_toast(&tr(title), &tr(text), file.into(), url.into());
        }
    }

    /// The keys that work everywhere, and the tray menu.
    fn download_from_anywhere(self: &Rc<Self>) {
        let tab = self.app.unwrap().get_tab();
        if tab.is_video {
            if self.add(&tab.url, &tab.title) {
                self.tell("Download started", &tab.title, "", "", false);
            }
        } else {
            self.tell("No video in the open tab", if tab.title.is_empty() { "Open a video in your browser first." } else { &tab.title }, "", "", true);
        }
    }

    fn event(self: &Rc<Self>, e: desktop::Event) {
        match e {
            desktop::Event::Hotkey => self.download_from_anywhere(),
            desktop::Event::HotkeyTaken => self.toast("These keys do not work", "Another program uses them. Choose other keys in Settings.", "", true),
            desktop::Event::Show => self.show_window(),
            desktop::Event::Quit => { let _ = slint::quit_event_loop(); }
            desktop::Event::Copied(text) => {
                let Some(url) = tab::normalize(&text).filter(|u| tab::kind(u).0) else { return };
                // The user can already download the open tab with one click.
                let known = self.queue.borrow().items.iter().any(|i| i.url == url);
                if !known && url != self.app.unwrap().get_tab().url.as_str() {
                    self.tell("Download the copied link?", &url, "", &url, false);
                }
            }
        }
    }

    // The Exact tab.

    fn open_exact(self: &Rc<Self>, link: &str) {
        let app = self.app.unwrap();
        app.set_page(2);
        let tab = app.get_tab();
        let (url, title) = match tab::normalize(link) {
            Some(url) => (url.clone(), url),
            None if tab.url.is_empty() || !(tab.is_video || self.exact.borrow().url.is_empty()) => return,
            None => (tab.url.to_string(), tab.title.to_string()),
        };
        if self.exact.borrow().url != url {
            let mut t = self.exact.borrow_mut();
            (t.url, t.title) = (url, title.clone());
            drop(t);
            app.set_exact_title(title.into());
            let e = app.get_exact();
            app.set_exact(Exact { start: 0.0, end: 0.0, ..e });
            self.read_exact();
        }
    }

    fn close_exact(&self) -> i32 {
        let mut t = self.exact.borrow_mut();
        t.run += 1;
        if let Some(mut p) = t.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
        t.run
    }

    /// Asks yt-dlp for the length, size, chapters and languages.
    fn read_exact(self: &Rc<Self>) {
        let app = self.app.unwrap();
        let run = self.close_exact();
        let url = self.exact.borrow().url.clone();
        if url.is_empty() {
            return;
        }
        app.set_exact_size("".into());
        app.set_exact_seconds(0.0);
        app.set_exact_chapters(0);
        app.set_exact_languages("".into());
        if !app.get_ready() {
            app.set_exact_note(tr("The details appear when the download tools are installed").into());
            return;
        }
        app.set_exact_busy(true);
        let weak = self.app.clone();
        let result = queue::details(&url, &self.settings(), move |d| {
            let _ = weak.upgrade_in_event_loop(move |_| with_state(|s| s.exact_details(run, d)));
        });
        match result {
            Ok(p) => self.exact.borrow_mut().process = Some(p),
            Err(e) => self.exact_details(run, Err(e)),
        }
    }

    fn exact_details(&self, run: i32, d: Result<queue::Details, String>) {
        if self.exact.borrow().run != run {
            return;
        }
        self.close_exact();
        let app = self.app.unwrap();
        app.set_exact_busy(false);
        match d {
            Ok(d) => {
                self.exact.borrow_mut().title = d.title.clone();
                app.set_exact_title(d.title.into());
                app.set_exact_note(if d.seconds > 0.0 { editor::show_time(d.seconds.floor()) } else { tr("The length is not known") }.into());
                app.set_exact_seconds(d.seconds);
                app.set_exact_size(d.size.into());
                app.set_exact_chapters(d.chapters as i32);
                let more = d.languages.len().saturating_sub(6);
                let mut names = d.languages.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
                if more > 0 {
                    names = tr(&format!("{names} and {more} more"));
                }
                app.set_exact_languages(names.into());
            }
            Err(e) => app.set_exact_note(tr(&format!("No details: {}", queue::explain(&e).0)).into()),
        }
    }

    fn download_exact(self: &Rc<Self>) {
        let s = self.settings();
        let mut e = self.app.unwrap().get_exact();
        if s.preset >= 2 {
            (e.gif, e.fit) = (false, 0);
        }
        let (url, title) = { let t = self.exact.borrow(); (t.url.clone(), t.title.clone()) };
        let plain = e == Exact::default();
        let video = Video { url, title, number: 0, pick: 1 };
        if self.queue.borrow_mut().add(&[video], None, (!plain).then_some(&e), &s) == 0 {
            self.toast("Already in the queue", "", "", false);
        }
        self.refresh(true);
    }

    fn show_presets(&self, save: bool) {
        let presets = self.presets.borrow();
        self.preset_names.set_vec(presets.iter().map(|p| p.name.as_str().into()).collect::<Vec<SharedString>>());
        if save {
            write_list("presets.json", &*presets);
        }
    }

    // The Songs tab.

    /// Without a link, it uses the open tab, but only when no other video is there. The user can want to keep the list.
    fn open_song(self: &Rc<Self>, link: &str) {
        let app = self.app.unwrap();
        app.set_page(SONG_PAGE);
        let tab = app.get_tab();
        match tab::normalize(link) {
            Some(url) => self.read_song(&url, &url),
            None if !link.trim().is_empty() => self.toast("This is not a link", "Copy the address of a video, then paste it here.", "", true),
            None if tab.is_video && self.song.borrow().url.is_empty() => self.read_song(&tab.url, &tab.title),
            None => {}
        }
    }

    fn close_song(&self) -> i32 {
        *self.player.borrow_mut() = None;
        *self.song_source.borrow_mut() = None;
        let mut t = self.song.borrow_mut();
        t.run += 1;
        if let Some(mut p) = t.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
        t.run
    }

    /// Asks yt-dlp for the addresses of the picture and the sound. Nothing is downloaded.
    fn read_song(self: &Rc<Self>, url: &str, title: &str) {
        let app = self.app.unwrap();
        if !app.get_ready() {
            app.set_song_note(tr("Wait until the download tools are installed").into());
            return;
        }
        let run = self.close_song();
        self.song.borrow_mut().url = url.into();
        self.songs.clear();
        app.set_song_url(url.into());
        app.set_song_title(title.into());
        app.set_song_note(tr("Opening the video").into());
        app.set_song_seconds(0.0);
        app.set_song_at(0.0);
        app.set_song_picture(false);
        app.set_song_playing(false);
        app.set_song_playhead(-1.0);
        app.set_song_searching(false);
        app.set_song_frame(Default::default());
        app.set_song_strip(Default::default());
        let weak = self.app.clone();
        let result = song::open(url, &self.settings(), move |s| {
            let _ = weak.upgrade_in_event_loop(move |_| with_state(|st| st.song_opened(run, s)));
        });
        match result {
            Ok(p) => self.song.borrow_mut().process = Some(p),
            Err(e) => self.song_opened(run, Err(e)),
        }
    }

    fn song_opened(&self, run: i32, result: Result<song::Source, String>) {
        if self.song.borrow().run != run {
            return;
        }
        let run = self.close_song();
        let app = self.app.unwrap();
        let source = match result {
            Ok(s) => s,
            Err(e) => return app.set_song_note(tr(queue::explain(&e).0).into()),
        };
        app.set_song_title(source.title.as_str().into());
        app.set_song_note("".into());
        app.set_song_seconds(source.info.seconds as f32);
        app.set_song_picture(source.info.width > 0 && !source.picture.is_empty());
        if let Some(s) = &source.listed {
            self.add_song(s, tr("Listed by the site"));
        }
        let weak = self.app.clone();
        let info = media::Info { width: if source.picture.is_empty() { 0 } else { source.info.width }, ..source.info };
        *self.player.borrow_mut() = Some(editor::Editor::remote(source.picture.as_str().into(), source.sound.as_str().into(), source.headers.clone(), info, move |show| {
            let _ = weak.upgrade_in_event_loop(move |a| with_state(|s| {
                // Late pictures of a video that was closed.
                if s.song.borrow().run != run {
                    return;
                }
                match show {
                    editor::Show::Frame(p) => a.set_song_frame(slint::Image::from_rgb8(p)),
                    editor::Show::Strip(p) => a.set_song_strip(slint::Image::from_rgb8(p)),
                    editor::Show::Playhead(at) => {
                        a.set_song_playing(at.is_some());
                        a.set_song_playhead(at.unwrap_or(-1.0) as f32);
                    }
                }
            }));
        }));
        *self.song_source.borrow_mut() = Some(source);
    }

    /// The newest song is on top, and each song is in the list one time.
    fn add_song(&self, s: &song::Song, moment: String) {
        let detail = [&s.artist, &s.album].iter().filter(|t| !t.is_empty()).map(|t| t.as_str()).collect::<Vec<_>>().join(", ");
        let found = Found { title: s.title.as_str().into(), detail: detail.into(), artist: s.artist.as_str().into(), moment: moment.into(), link: s.link.as_str().into() };
        if let Some(i) = self.songs.iter().position(|f| f.title == found.title && f.artist == found.artist) {
            self.songs.remove(i);
        }
        self.songs.insert(0, found);
    }

    fn play_song(&self) {
        let app = self.app.unwrap();
        let player = self.player.borrow();
        let Some(e) = player.as_ref() else { return };
        if app.get_song_playing() {
            return e.stop();
        }
        let at = app.get_song_at() as f64;
        app.set_song_playing(true);
        e.play(at, (at + song::PART).min(e.info.seconds));
    }

    fn find_song(&self) {
        let app = self.app.unwrap();
        let Some(source) = self.song_source.borrow().clone() else { return };
        if app.get_song_searching() {
            return;
        }
        // Near the end, the search uses the last part.
        let at = (app.get_song_at() as f64).min(source.info.seconds - song::PART).max(0.0);
        let (run, weak) = (self.song.borrow().run, self.app.clone());
        app.set_song_searching(true);
        app.set_song_note("".into());
        thread::spawn(move || {
            let result = song::find(&source, at);
            let _ = weak.upgrade_in_event_loop(move |a| with_state(|st| {
                if st.song.borrow().run != run {
                    return;
                }
                a.set_song_searching(false);
                let time = editor::show_time(at.floor() as f32);
                match result {
                    Ok(Some(s)) => st.add_song(&s, tr(&format!("At {time}"))),
                    Ok(None) => a.set_song_note(tr(&format!("No song found at {time}. Try a moment with clear music and no talking")).into()),
                    Err(e) => a.set_song_note(tr(queue::explain(&e).0).into()),
                }
            }));
        });
    }

    // The editor.

    fn edit(self: &Rc<Self>, file: PathBuf) {
        let app = self.app.unwrap();
        let info = match media::probe(&file) {
            Ok(i) => i,
            Err(e) => return self.toast("Cannot open the file", &e, "", true),
        };
        *self.editor.borrow_mut() = None;
        app.set_mini(false);
        app.set_page(3);
        app.set_edit_file(file.to_string_lossy().as_ref().into());
        app.set_edit_name(file.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
        app.set_edit_seconds(info.seconds as f32);
        app.set_edit_picture(info.width > 0);
        app.set_edit_sound(info.sound);
        app.set_edit_start(0.0);
        app.set_edit_end(0.0);
        app.set_edit_removes(false);
        app.set_edit_kind(if info.width > 0 { 0 } else { 2 });
        app.set_edit_frame(Default::default());
        app.set_edit_strip(Default::default());
        app.set_edit_progress(-1.0);
        let weak = self.app.clone();
        let name = app.get_edit_file();
        *self.editor.borrow_mut() = Some(editor::Editor::open(file, info, move |show| {
            let name = name.clone();
            let _ = weak.upgrade_in_event_loop(move |a| {
                // Late pictures of a file that was closed.
                if a.get_edit_file() != name {
                    return;
                }
                match show {
                    editor::Show::Frame(p) => a.set_edit_frame(slint::Image::from_rgb8(p)),
                    editor::Show::Strip(p) => a.set_edit_strip(slint::Image::from_rgb8(p)),
                    editor::Show::Playhead(at) => {
                        a.set_edit_playing(at.is_some());
                        a.set_edit_playhead(at.unwrap_or(-1.0) as f32);
                    }
                }
            });
        }));
    }

    fn edit_play(&self) {
        let app = self.app.unwrap();
        let editor = self.editor.borrow();
        let Some(e) = editor.as_ref() else { return };
        if app.get_edit_playing() {
            return e.stop();
        }
        let end = if app.get_edit_end() > 0.0 { app.get_edit_end() as f64 } else { e.info.seconds };
        app.set_edit_playing(true);
        e.play(app.get_edit_start() as f64, end);
    }

    fn edit_export(&self) {
        let app = self.app.unwrap();
        let editor = self.editor.borrow();
        let Some(e) = editor.as_ref() else { return };
        e.stop();
        e.cancel.store(false, Relaxed);
        let kind = [media::Kind::Video, media::Kind::Gif, media::Kind::Sound][app.get_edit_kind().clamp(0, 2) as usize];
        let edit = media::Edit {
            start: app.get_edit_start() as f64,
            end: app.get_edit_end() as f64,
            remove: app.get_edit_removes(),
            shape: app.get_edit_shape(),
            mute: app.get_edit_mute(),
            kind,
            megabytes: if kind == media::Kind::Video { queue::SIZES[app.get_edit_fit().clamp(0, 3) as usize] } else { 0 },
        };
        app.set_edit_progress(0.0);
        let (file, cancel, weak) = (e.file.clone(), e.cancel.clone(), self.app.clone());
        thread::spawn(move || {
            let output = media::free_name(&file, "cut", media::extension(kind));
            let shown = Cell::new(0.0);
            let report = |part: f32| if part - shown.get() >= 0.01 {
                shown.set(part);
                let _ = weak.upgrade_in_event_loop(move |a| if a.get_edit_progress() >= 0.0 { a.set_edit_progress(part) });
            };
            let result = media::export(&file, &output, &edit, &report, &cancel);
            let stopped = cancel.load(Relaxed);
            let _ = weak.upgrade_in_event_loop(move |a| {
                a.set_edit_progress(-1.0);
                with_state(|s| match result {
                    Ok(()) => s.tell(&format!("Saved {}", output.file_name().unwrap_or_default().to_string_lossy()), &format!("In {}", parent(&output)), &output.to_string_lossy(), "", false),
                    Err(e) if !stopped => s.tell("Could not save the file", &e, "", "", true),
                    _ => {}
                });
            });
        });
    }

    // Failures.

    fn fix(self: &Rc<Self>, i: usize) {
        let fix = match self.queue.borrow().items.get(i) {
            Some(item) => queue::explain(&item.note).1,
            None => return,
        };
        match fix {
            Fix::SignIn => {
                let mut s = self.settings();
                (s.advanced, s.cookies) = (true, true);
                self.store(s);
                self.toast("Your Firefox sign-in is on", "Sign in to the site in Firefox first. You can turn this off in Settings, under Advanced.", "", false);
            }
            Fix::Update | Fix::Tools => {
                self.app.unwrap().set_ready(false);
                self.install(fix == Fix::Update);
            }
            Fix::None => {}
        }
        self.queue.borrow_mut().toggle(i);
        self.refresh(true);
    }

    fn report(&self, i: usize) {
        if let Some(item) = self.queue.borrow().items.get(i) {
            let app = self.app.unwrap();
            let text = format!("tabrip {} on {}\n{}\nLink: {}\nProblem: {}\n\n{}",
                env!("CARGO_PKG_VERSION"), std::env::consts::OS, app.get_tool_note(), item.url, item.note, item.log);
            app.invoke_copy_text(text.into());
        }
    }

    fn update_app(self: &Rc<Self>) {
        let app = self.app.clone();
        self.app.unwrap().set_app_note(tr("Looking for a new version").into());
        thread::spawn(move || {
            let result = tools::app_update().and_then(|new| match new {
                Some(_) => tools::install_app_update().map(Some),
                None => Ok(None),
            });
            let _ = app.upgrade_in_event_loop(move |a| match result {
                Ok(None) => a.set_app_note(tr(&app_note()).into()),
                Ok(Some(exe)) => {
                    desktop::release_instance();
                    let _ = tools::command(exe).arg("--updated").spawn();
                    let _ = slint::quit_event_loop();
                }
                Err(e) => a.set_app_note(tr(&e).into()),
            });
        });
    }

    fn toast(&self, title: &str, text: &str, file: &str, error: bool) {
        self.toast_with(title, text, file, "", error);
    }

    fn toast_with(&self, title: &str, text: &str, file: &str, url: &str, error: bool) {
        let id = self.next_toast.replace(self.next_toast.get() + 1);
        while self.toasts.row_count() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(Toast { id, title: tr(title).into(), text: tr(text).into(), file: file.into(), folder: Path::new(file).is_dir(), url: url.into(), error });
    }

    /// Copies the queue to the window, saves it, and keeps the timer on only while there is work.
    fn refresh(self: &Rc<Self>, save: bool) {
        let queue = self.queue.borrow();
        let rows: Vec<Job> = queue.items.iter().map(job).collect();
        while self.jobs.row_count() > rows.len() {
            self.jobs.remove(self.jobs.row_count() - 1);
        }
        for (i, row) in rows.into_iter().enumerate() {
            match self.jobs.row_data(i) {
                None => self.jobs.push(row),
                Some(old) if old != row => self.jobs.set_row_data(i, row),
                _ => {}
            }
        }
        let app = self.app.unwrap();
        app.set_running(queue.items.iter().filter(|i| i.state == JobState::Active).count() as i32);
        app.set_busy(queue.busy());
        if let Some(t) = &*self.tray.borrow() {
            t.set_note(if app.get_running() > 0 { tr(&format!("{} in progress", app.get_running())).into() } else { "".into() });
        }
        if save {
            queue.save();
        }
        let run = queue.busy() && app.get_ready();
        if run && !self.timer.running() {
            let weak = Rc::downgrade(self);
            self.timer.start(TimerMode::Repeated, Duration::from_millis(150), move || {
                if let Some(state) = weak.upgrade() {
                    state.tick();
                }
            });
        } else if !run {
            self.timer.stop();
        }
    }

    fn tick(self: &Rc<Self>) {
        let s = self.settings();
        let before = self.app.unwrap().get_running();
        let ended = self.queue.borrow_mut().tick(&s);
        for id in &ended {
            if let Some(item) = self.queue.borrow().items.iter().find(|i| i.id == *id) {
                if item.state == JobState::Done {
                    self.history.borrow_mut().add(item);
                }
                self.announce(item, &s);
            }
        }
        if s.auto_clear {
            self.queue.borrow_mut().auto_clear();
        }
        self.refresh(false);
        if !ended.is_empty() || before != self.app.unwrap().get_running() {
            self.queue.borrow().save();
        }
    }

    fn announce(&self, item: &Item, s: &Settings) {
        if !s.notify {
            return;
        }
        let mut file = item.file.as_deref().filter(|_| item.state == JobState::Done);
        let count = |n: usize| if n == 1 { "1 video".into() } else { format!("{n} videos") };
        let (title, text) = match file {
            // One notification for a full playlist is enough.
            _ if item.batch != 0 => {
                let Some((done, failed)) = self.queue.borrow().batch_result(item.batch) else { return };
                file = self.queue.borrow().items.iter().any(|i| i.batch == item.batch && i.file.is_some()).then_some(&item.folder);
                let name = item.folder.to_string_lossy();
                match failed {
                    0 => (format!("Saved {}", count(done)), format!("In {name}")),
                    _ => (format!("Saved {}, {failed} failed", count(done)), "Open the queue to try again.".into()),
                }
            }
            Some(f) => (format!("Saved {}", item.title), format!("In {}", parent(f))),
            None => (format!("Could not download {}", item.title), queue::explain(&item.note).0.into()),
        };
        let path = file.map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        self.app.unwrap().window().with_winit_window(|w| if !w.has_focus() {
            w.request_user_attention(Some(UserAttentionType::Informational));
        });
        self.tell(&title, &text, &path, "", file.is_none());
    }

    fn show_tab(&self, tab: TabInfo) {
        let app = self.app.unwrap();
        if app.get_tab().url != tab.url {
            app.set_has_thumb(false);
            app.set_length("".into());
            if let Some(id) = preview::id(&tab.url).filter(|_| self.settings().preview) {
                let (id, url, app) = (id.to_string(), tab.url.clone(), self.app.clone());
                thread::spawn(move || {
                    // The user can open another tab before these arrive.
                    if let Some(pixels) = preview::thumbnail(&id) {
                        let url = url.clone();
                        let _ = app.upgrade_in_event_loop(move |a| if a.get_tab().url == url {
                            a.set_thumb(slint::Image::from_rgb8(pixels));
                            a.set_has_thumb(true);
                        });
                    }
                    if let Some(length) = preview::length(&id) {
                        let _ = app.upgrade_in_event_loop(move |a| if a.get_tab().url == url {
                            a.set_length(length.into());
                        });
                    }
                });
            }
        }
        let known = self.sites.borrow().get(tab.site.as_str()).copied();
        let mut s = self.settings();
        let new_site = app.get_tab().site != tab.site;
        app.set_tab(tab);
        if let Some(preset) = known.filter(|p| new_site && s.sites && *p != s.preset) {
            s.preset = preset;
            self.store(s);
        }
        if app.get_page() == 2 {
            with_state(|s| s.open_exact(""));
        }
        if app.get_page() == SONG_PAGE {
            with_state(|s| s.open_song(""));
        }
    }

    /// A known video goes to the queue. For all other pages, look for the videos on the page first.
    /// Returns true when a download was added.
    fn add(self: &Rc<Self>, url: &str, title: &str) -> bool {
        if !tab::kind(url).0 {
            self.open_list(url);
            return false;
        }
        let s = self.settings();
        if let Some(file) = self.history.borrow().find(url, s.preset) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            self.tell("You already have this video", &name, &file.to_string_lossy(), url, false);
            return false;
        }
        self.get(url, title)
    }

    /// Adds a video without a look at the files that the user has.
    fn get(self: &Rc<Self>, url: &str, title: &str) -> bool {
        let video = Video { url: url.into(), title: title.into(), number: 0, pick: 1 };
        self.enqueue(&[video], None)
    }

    fn enqueue(self: &Rc<Self>, videos: &[Video], playlist: Option<&str>) -> bool {
        let s = self.settings();
        let added = self.queue.borrow_mut().add(videos, playlist, None, &s) > 0;
        if !added {
            self.toast("Already in the queue", &videos.first().map(|v| v.title.clone()).unwrap_or_default(), "", false);
        }
        self.refresh(true);
        added
    }

    fn close_list(&self) {
        let mut list = self.list.borrow_mut();
        list.run += 1;
        if let Some(mut p) = list.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
        self.app.unwrap().set_list_busy(false);
    }

    fn open_list(self: &Rc<Self>, page: &str) {
        let app = self.app.unwrap();
        if !app.get_ready() {
            return self.toast("The download tools are not ready", "Try again when they are installed.", "", false);
        }
        self.close_list();
        let run = self.list.borrow().run;
        *self.list.borrow_mut() = List { run, ..Default::default() };
        self.entries.set_vec(vec![]);
        app.set_list_title(tr("Reading the page").into());
        app.set_picked(0);
        app.set_list_busy(true);
        app.set_page(LIST_PAGE);
        let (a, b) = (self.app.clone(), self.app.clone());
        let result = playlist::read(
            page.into(),
            move |e| { let _ = a.upgrade_in_event_loop(move |_| with_state(|s| s.list_entry(run, e))); },
            move |error| { let _ = b.upgrade_in_event_loop(move |_| with_state(|s| s.list_end(run, error))); },
        );
        match result {
            Ok(p) => self.list.borrow_mut().process = Some(p),
            Err(e) => self.list_end(run, Some(e)),
        }
    }

    fn list_entry(self: &Rc<Self>, run: i32, e: playlist::Entry) {
        let mut list = self.list.borrow_mut();
        if list.run != run {
            return;
        }
        if list.entries.is_empty() {
            list.saved = playlist::saved(Path::new(self.settings().folder.as_str()), &e.playlist);
            self.app.unwrap().set_list_title(e.playlist.as_str().into());
        }
        let saved = list.saved.contains(&e.id);
        let detail = match (e.available(), saved) {
            (false, _) => "Not available",
            (_, true) => "Already saved",
            _ => &e.length,
        };
        let on = e.available() && !saved;
        self.entries.push(Entry { title: e.title.as_str().into(), detail: tr(detail).into(), on, available: e.available() });
        list.entries.push(e);
        self.count_picked();
    }

    fn list_end(self: &Rc<Self>, run: i32, error: Option<String>) {
        if self.list.borrow().run != run {
            return;
        }
        self.close_list();
        let app = self.app.unwrap();
        let entries = self.list.borrow().entries.clone();
        match &entries[..] {
            [] => {
                app.set_page(0);
                self.toast("No video found", &error.unwrap_or("This page has no video that yt-dlp can get.".into()), "", true);
            }
            // The page is a single video, so there is nothing to choose.
            [one] if one.number == 0 => {
                app.set_page(1);
                self.enqueue(&[one.video()], None);
            }
            _ => {}
        }
    }

    fn count_picked(&self) {
        self.app.unwrap().set_picked(self.entries.iter().filter(|e| e.on).count() as i32);
    }

    /// Installs the tools on another thread. `update` gets the newest yt-dlp.
    fn install(&self, update: bool) {
        let app = self.app.clone();
        let look = self.settings().auto_update;
        thread::spawn(move || {
            let say = |text: &str| {
                let text = SharedString::from(tr(text));
                let _ = app.upgrade_in_event_loop(move |a| a.set_tool_note(text));
            };
            let result = if update {
                say("Updating yt-dlp");
                tools::update_yt_dlp()
            } else {
                tools::install(say).and_then(|_| {
                    if look && tools::yt_dlp_is_old() {
                        say("Updating yt-dlp");
                        return tools::update_yt_dlp();
                    }
                    Ok(())
                })
            };
            let version = tools::version();
            let _ = app.upgrade_in_event_loop(move |a| a.invoke_installed(
                tools::ready(),
                version.map_or(tr("yt-dlp is not installed").into(), |v| slint::format!("yt-dlp {v}")),
                result.err().unwrap_or_default().into(),
            ));
        });
    }
}

const LIST_PAGE: i32 = 6;
const SONG_PAGE: i32 = 8;

fn app_note() -> String {
    format!("This is the newest version, {}", env!("CARGO_PKG_VERSION"))
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

/// Gives results from other threads to the state. Call it only on the window thread.
fn with_state(f: impl FnOnce(&Rc<State>)) {
    let state = STATE.with_borrow(|s| s.clone());
    if let Some(state) = state {
        f(&state);
    }
}

fn set_language(setting: i32) {
    if let Err(e) = slint::select_bundled_translation(lang::choose(setting)) {
        eprintln!("The language did not change: {e}");
    }
}

fn parent(file: &Path) -> String {
    file.parent().unwrap_or(file).to_string_lossy().to_string()
}

fn job(i: &Item) -> Job {
    let percent = i.progress * 100.0;
    let detail = match i.state {
        JobState::Waiting => "Waiting".into(),
        JobState::Active if i.progress == 0.0 || i.progress == 1.0 => i.note.clone(),
        JobState::Active if i.note.is_empty() => format!("{percent:.0}%"),
        // "2.5 MB/s, 1:15 left" has two parts.
        JobState::Active => format!("{percent:.0}%, {}", i.note.split(", ").map(tr).collect::<Vec<_>>().join(", ")),
        JobState::Paused => format!("Paused at {percent:.0}%"),
        JobState::Done => i.file.as_deref().map(parent).unwrap_or_default(),
        JobState::Failed => queue::explain(&i.note).0.into(),
    };
    let fix = match queue::explain(&i.note).1 {
        _ if i.state != JobState::Failed => "",
        Fix::SignIn => "Use Firefox sign-in",
        Fix::Update => "Update and retry",
        Fix::Tools => "Install and retry",
        Fix::None => "",
    };
    // A finished download shows its folder, which is not our text.
    let detail = if i.state == JobState::Done { detail } else { tr(&detail) };
    Job { title: i.title.as_str().into(), detail: detail.into(), progress: i.progress, state: i.state, fix: tr(fix).into() }
}

#[cfg(not(windows))]
fn desktop_toast(_title: &str, _text: &str, _file: String, _url: String) {}

#[cfg(windows)]
fn desktop_toast(title: &str, text: &str, file: String, url: String) {
    use tauri_winrt_notification::Toast;
    let mut toast = Toast::new(APP_ID).title(title).text1(text);
    if !url.is_empty() {
        toast = toast.add_button(&tr(if file.is_empty() { "Download" } else { "Download again" }), "get");
    }
    let toast = toast.on_activated(move |action| {
        if action.as_deref() == Some("get") {
            let url = url.clone();
            let _ = slint::invoke_from_event_loop(move || with_state(|s| { s.get(&url, &url); }));
        } else if !file.is_empty() {
            tools::reveal(Path::new(&file));
        }
        Ok(())
    });
    if let Err(e) = toast.show() {
        eprintln!("No desktop notification: {e}");
    }
}

#[cfg(windows)]
const APP_ID: &str = "tabrip";

/// Windows shows a notification only for an app name that it knows.
#[cfg(windows)]
fn register_app_name() {
    let key = format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}");
    let _ = tools::command("reg.exe").args(["add", &key, "/v", "DisplayName", "/d", APP_ID, "/f"]).spawn();
}

fn main() -> Result<(), slint::PlatformError> {
    let flag = |name: &str| std::env::args().any(|a| a == name);
    if !desktop::first_instance(flag("--updated")) {
        return Ok(());
    }
    let app = App::new()?;
    let state = Rc::new(State {
        app: app.as_weak(),
        queue: RefCell::new(Queue::load()),
        jobs: Default::default(),
        toasts: Default::default(),
        next_toast: Cell::new(0),
        timer: Timer::default(),
        watch: Arc::new(AtomicBool::new(true)),
        list: Default::default(),
        entries: Default::default(),
        history: RefCell::new(History::load()),
        options: Default::default(),
        sites: RefCell::new(read_list("sites.json")),
        exact: Default::default(),
        presets: RefCell::new(read_list("presets.json")),
        autostart: Cell::new(false),
        preset_names: Default::default(),
        editor: Default::default(),
        song: Default::default(),
        song_source: Default::default(),
        player: Default::default(),
        songs: Default::default(),
        tray: Default::default(),
    });
    STATE.set(Some(state.clone()));
    app.set_entries(state.entries.clone().into());
    app.set_jobs(state.jobs.clone().into());
    app.set_toasts(state.toasts.clone().into());

    app.set_presets(state.preset_names.clone().into());
    app.set_songs(state.songs.clone().into());
    state.show_presets(false);
    
    app.global::<Clock>().on_show(|t| editor::show_time(t).into());
    app.global::<Clock>().on_read(|t| editor::read_time(&t).unwrap_or(-1.0));

    let s = settings::load();
    state.watch.store(s.watch, Relaxed);
    state.options.hotkey.store(s.hotkey, Relaxed);
    state.options.offers.store(s.offers, Relaxed);
    state.autostart.set(s.autostart);
    set_language(s.language);
    app.set_app_note(tr(&format!("This is version {}", env!("CARGO_PKG_VERSION"))).into());
    state.show_tray(s.tray);
    app.global::<Prefs>().set_s(s);

    macro_rules! on {
        ($target:expr, $event:ident, |$s:ident $(, $arg:ident)*| $body:expr) => {{
            let $s = state.clone();
            $target.$event(move |$($arg),*| $body);
        }};
    }
    on!(app.global::<Prefs>(), on_save, |st| st.store(st.settings()));
    on!(app, on_reset, |st| st.store(settings::defaults()));
    on!(app, on_drag, |st| { st.app.unwrap().window().with_winit_window(|w| w.drag_window()); });
    on!(app, on_minimize, |st| st.app.unwrap().window().set_minimized(true));
    on!(app, on_quit, |st| {
        if st.settings().tray {
            let _ = st.app.unwrap().hide();
        } else {
            let _ = slint::quit_event_loop();
        }
    });
    on!(app, on_open_exact, |st, link| st.open_exact(&link));
    on!(app, on_read_exact, |st| st.read_exact());
    on!(app, on_download_exact, |st| st.download_exact());
    on!(app, on_save_preset, |st, name| {
        let exact = Exact { start: 0.0, end: 0.0, ..st.app.unwrap().get_exact() };
        st.presets.borrow_mut().retain(|p| p.name != name.as_str());
        st.presets.borrow_mut().push(Preset { name: name.into(), format: st.settings().preset, exact });
        st.show_presets(true);
    });
    on!(app, on_use_preset, |st, i| {
        let app = st.app.unwrap();
        let now = app.get_exact();
        let mut s = st.settings();
        if let Some(p) = st.presets.borrow().get(i as usize) {
            app.set_exact(Exact { start: now.start, end: now.end, ..p.exact.clone() });
            s.preset = p.format.clamp(0, 3);
        }
        st.store(s);
        st.read_exact();
    });
    on!(app, on_remove_preset, |st, i| {
        if (i as usize) < st.presets.borrow().len() {
            st.presets.borrow_mut().remove(i as usize);
            st.show_presets(true);
        }
    });
    on!(app, on_open_song, |st, link| st.open_song(&link));
    on!(app, on_song_from_tab, |st| {
        let tab = st.app.unwrap().get_tab();
        st.read_song(&tab.url, &tab.title);
    });
    on!(app, on_close_song, |st| {
        st.close_song();
        st.song.borrow_mut().url.clear();
        st.songs.clear();
        let app = st.app.unwrap();
        app.set_song_url("".into());
        app.set_song_title("".into());
        app.set_song_note("".into());
        app.set_song_seconds(0.0);
    });
    on!(app, on_song_seek, |st, at| if let Some(e) = &*st.player.borrow() { e.seek(at as f64) });
    on!(app, on_song_play, |st| st.play_song());
    on!(app, on_find_song, |st| st.find_song());
    on!(app, on_edit_choose, |st| choose_video(st.app.clone(), st.settings().folder.to_string()));
    on!(app, on_edit_open, |st, file| st.edit(file.as_str().into()));
    on!(app, on_edit_job, |st, i| {
        let file = st.queue.borrow().items.get(i as usize).and_then(|i| i.file.clone());
        if let Some(f) = file {
            st.edit(f);
        }
    });
    on!(app, on_edit_close, |st| {
        *st.editor.borrow_mut() = None;
        st.app.unwrap().set_edit_file("".into());
        st.app.unwrap().set_edit_playing(false);
    });
    on!(app, on_edit_seek, |st, at| if let Some(e) = &*st.editor.borrow() { e.seek(at as f64) });
    on!(app, on_edit_play, |st| st.edit_play());
    on!(app, on_edit_export, |st| st.edit_export());
    on!(app, on_edit_cancel, |st| if let Some(e) = &*st.editor.borrow() { e.cancel.store(true, Relaxed) });
    on!(app, on_fix_job, |st, i| st.fix(i as usize));
    on!(app, on_report_job, |st, i| st.report(i as usize));
    on!(app, on_get_anyway, |st, url| {
        let tab = st.app.unwrap().get_tab();
        let title = if tab.url == url { tab.title } else { url.clone() };
        st.get(&url, &title);
    });
    on!(app, on_update_app, |st| st.update_app());

    on!(app, on_download_tab, |st| {
        let tab = st.app.unwrap().get_tab();
        !tab.url.is_empty() && st.add(&tab.url, &tab.title)
    });
    on!(app, on_download_link, |st, text| {
        let url = tab::normalize(&text);
        if let Some(url) = &url {
            st.add(url, url);
            st.app.unwrap().set_link(SharedString::new());
        }
        url.is_some()
    });
    on!(app, on_tab_playlist, |st| st.open_list(&st.app.unwrap().get_tab().url));
    app.on_has_playlist(|text| tab::normalize(&text).is_some_and(|u| tab::kind(&u).1));
    on!(app, on_link_playlist, |st, text| {
        if let Some(url) = tab::normalize(&text) {
            st.app.unwrap().set_link(SharedString::new());
            st.open_list(&url);
        }
    });
    on!(app, on_pick, |st, i| {
        if let Some(mut e) = st.entries.row_data(i as usize).filter(|e| e.available) {
            e.on = !e.on;
            st.entries.set_row_data(i as usize, e);
            st.count_picked();
        }
    });
    on!(app, on_pick_all, |st| {
        let on = !st.entries.iter().any(|e| e.on);
        st.entries.set_vec(st.entries.iter().map(|e| Entry { on: on && e.available, ..e }).collect::<Vec<_>>());
        st.count_picked();
    });
    on!(app, on_close_list, |st| { st.close_list(); st.app.unwrap().set_page(0); });
    on!(app, on_download_list, |st| {
        st.close_list();
        let (videos, title) = {
            let list = st.list.borrow();
            let picked = list.entries.iter().zip(st.entries.iter()).filter(|(_, row)| row.on);
            (picked.map(|(e, _)| e.video()).collect::<Vec<_>>(), list.entries.first().map(|e| e.playlist.clone()))
        };
        st.app.unwrap().set_page(1);
        st.enqueue(&videos, title.as_deref());
    });
    on!(app, on_toggle, |st, i| { st.queue.borrow_mut().toggle(i as usize); st.refresh(true); });
    on!(app, on_toggle_all, |st| { st.queue.borrow_mut().toggle_all(); st.refresh(true); });
    on!(app, on_remove, |st, i| { st.queue.borrow_mut().remove(i as usize); st.refresh(true); });
    on!(app, on_clear_finished, |st| { st.queue.borrow_mut().clear_finished(); st.refresh(true); });
    on!(app, on_reveal_job, |st, i| {
        let file = st.queue.borrow().items.get(i as usize).and_then(|i| i.file.clone());
        match file {
            Some(f) if f.exists() => tools::reveal(&f),
            _ => st.toast("File not found", "It was moved or deleted.", "", true),
        }
    });
    app.on_reveal(|file| tools::reveal(Path::new(file.as_str())));
    app.on_open(|file| tools::open(Path::new(file.as_str())));
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.on_open_licenses(|| {
        let file = std::env::temp_dir().join("tabrip-licenses.txt");
        // The file can be open already, so an old copy is fine when a new one cannot be written.
        let _ = std::fs::write(&file, include_str!("../licenses.txt"));
        tools::open(&file);
    });
    on!(app, on_close_toast, |st, id| {
        if let Some(i) = st.toasts.iter().position(|t| t.id == id) {
            st.toasts.remove(i);
        }
    });
    on!(app, on_open_folder, |st| {
        let folder = st.settings().folder;
        let _ = std::fs::create_dir_all(folder.as_str());
        tools::open(Path::new(folder.as_str()));
    });
    on!(app, on_choose_folder, |st| choose_folder(st.app.clone(), st.settings().folder.to_string()));
    on!(app, on_folder_chosen, |st, folder| {
        let mut s = st.settings();
        s.folder = folder;
        st.store(s);
    });
    on!(app, on_update_tools, |st| {
        if st.queue.borrow().busy() {
            st.toast("Downloads are running", "Pause them, then update yt-dlp.", "", true);
        } else {
            st.app.unwrap().set_ready(false);
            st.install(true);
        }
    });
    on!(app, on_installed, |st, ready, version, error| {
        let app = st.app.unwrap();
        app.set_ready(ready);
        app.set_tool_note(version.clone());
        if !error.is_empty() {
            st.toast("The download tools are not ready", &error, "", true);
        }
        st.refresh(false);
    });

    app.set_ready(tools::ready());
    state.install(false);
    state.refresh(false);

    #[cfg(windows)]
    register_app_name();
    state.attach_window();
    let weak = app.as_weak();
    desktop::listen(state.options.clone(), move |e| {
        let _ = weak.upgrade_in_event_loop(move |_| with_state(|s| s.event(e)));
    });

    if flag("--sample") {
        state.show_tab(TabInfo {
            title: "Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film".into(),
            url: "https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=PLsample".into(),
            site: "youtube.com".into(),
            is_video: true,
            is_playlist: true,
        });
    } else {
        watch_tabs(app.as_weak(), state.watch.clone());
    }

    // A file from "Open with" in Windows.
    if let Some(file) = std::env::args_os().skip(1).map(PathBuf::from).find(|f| f.is_file()) {
        state.edit(file);
    }

    // With "--tray", only the icon next to the clock shows.
    if !(flag("--tray") && state.tray.borrow().is_some()) {
        app.show()?;
    }
    let result = slint::run_event_loop_until_quit();
    state.close_list();
    state.close_exact();
    state.close_song();
    *state.editor.borrow_mut() = None;
    state.queue.borrow_mut().shut_down();
    result
}

fn watch_tabs(app: Weak<App>, watch: Arc<AtomicBool>) {
    thread::spawn(move || {
        let Some(mut watcher) = tab::Watcher::new() else { return };
        let mut shown = None;
        loop {
            let found = if watch.load(Relaxed) { watcher.poll() } else { None };
            if found != shown {
                shown = found.clone();
                let info = found.map_or_else(TabInfo::default, |t| TabInfo {
                    title: t.title.into(),
                    url: t.url.into(),
                    site: t.site.into(),
                    is_video: t.is_video,
                    is_playlist: t.is_playlist,
                });
                if app.upgrade_in_event_loop(move |_| with_state(|s| s.show_tab(info))).is_err() {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(700));
        }
    });
}

#[cfg(not(windows))]
fn choose_folder(_app: Weak<App>, _now: String) {}

#[cfg(windows)]
fn choose_folder(app: Weak<App>, now: String) {
    thread::spawn(move || {
        let dialog = rfd::FileDialog::new().set_title(tr("Choose the save folder")).set_directory(now);
        if let Some(folder) = dialog.pick_folder() {
            let folder = SharedString::from(folder.to_string_lossy().as_ref());
            let _ = app.upgrade_in_event_loop(move |a| a.invoke_folder_chosen(folder));
        }
    });
}

#[cfg(not(windows))]
fn choose_video(_app: Weak<App>, _now: String) {}

#[cfg(windows)]
fn choose_video(app: Weak<App>, now: String) {
    thread::spawn(move || {
        let kinds = ["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "gif", "mp3", "m4a", "opus", "ogg", "wav", "flac"];
        let dialog = rfd::FileDialog::new().set_title(tr("Choose a video")).set_directory(now).add_filter("Video and sound", &kinds);
        if let Some(file) = dialog.pick_file() {
            let file = SharedString::from(file.to_string_lossy().as_ref());
            let _ = app.upgrade_in_event_loop(move |a| a.invoke_edit_open(file));
        }
    });
}
