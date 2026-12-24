#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod playlist;
mod preview;
mod queue;
mod settings;
#[cfg_attr(not(windows), allow(dead_code))]
mod tab;
mod tools;

use queue::{Item, Queue, Video};
use slint::winit_030::{WinitWindowAccessor, winit::window::UserAttentionType};
use slint::{ComponentHandle, Model, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::path::Path;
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
        if let Err(e) = settings::save(&s) {
            self.toast("Settings not saved", &e.to_string(), "", true);
        }
        self.app.unwrap().global::<Prefs>().set_s(s);
    }

    fn toast(&self, title: &str, text: &str, file: &str, error: bool) {
        let id = self.next_toast.replace(self.next_toast.get() + 1);
        while self.toasts.row_count() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(Toast { id, title: title.into(), text: text.into(), file: file.into(), folder: Path::new(file).is_dir(), error });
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
        let count = |n: usize| format!("{n} video{}", if n == 1 { "" } else { "s" });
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
            None => (format!("Could not download {}", item.title), item.note.clone()),
        };
        let path = file.map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        self.toast(&title, &text, &path, file.is_none());
        // The user cannot see our own notification when another window is in front.
        let seen = self.app.unwrap().window().with_winit_window(|w| {
            if !w.has_focus() {
                w.request_user_attention(Some(UserAttentionType::Informational));
            }
            w.has_focus()
        });
        if seen == Some(false) {
            desktop_toast(&title, &text, path);
        }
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
        app.set_tab(tab);
    }

    /// A known video goes to the queue. For all other pages, look for the videos on the page first.
    fn add(self: &Rc<Self>, url: &str, title: &str) {
        if !tab::kind(url).0 {
            return self.open_list(url);
        }
        let video = Video { url: url.into(), title: title.into(), number: 0, pick: 1 };
        self.enqueue(&[video], None);
    }

    fn enqueue(self: &Rc<Self>, videos: &[Video], playlist: Option<&str>) {
        let s = self.settings();
        if self.queue.borrow_mut().add(videos, playlist, &s) == 0 {
            self.toast("Already in the queue", &videos.first().map(|v| v.title.clone()).unwrap_or_default(), "", false);
        }
        self.refresh(true);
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
        app.set_list_title("Reading the page".into());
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
        self.entries.push(Entry { title: e.title.as_str().into(), detail: detail.into(), on, available: e.available() });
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
        thread::spawn(move || {
            let say = |text: &str| {
                let text = SharedString::from(text);
                let _ = app.upgrade_in_event_loop(move |a| a.set_tool_note(text));
            };
            let result = if update {
                say("Updating yt-dlp");
                tools::update_yt_dlp()
            } else {
                tools::install(say)
            };
            let version = tools::version();
            let _ = app.upgrade_in_event_loop(move |a| a.invoke_installed(
                tools::ready(),
                version.map_or("yt-dlp is not installed".into(), |v| slint::format!("yt-dlp {v}")),
                result.err().unwrap_or_default().into(),
            ));
        });
    }
}

const LIST_PAGE: i32 = 4;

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

fn parent(file: &Path) -> String {
    file.parent().unwrap_or(file).to_string_lossy().to_string()
}

fn job(i: &Item) -> Job {
    let percent = i.progress * 100.0;
    let detail = match i.state {
        JobState::Waiting => "Waiting".into(),
        JobState::Active if i.progress == 0.0 || i.progress == 1.0 => i.note.clone(),
        JobState::Active if i.note.is_empty() => format!("{percent:.0}%"),
        JobState::Active => format!("{percent:.0}%, {}", i.note),
        JobState::Paused => format!("Paused at {percent:.0}%"),
        JobState::Done => i.file.as_deref().map(parent).unwrap_or_default(),
        JobState::Failed => i.note.clone(),
    };
    Job { title: i.title.as_str().into(), detail: detail.into(), progress: i.progress, state: i.state }
}

#[cfg(not(windows))]
fn desktop_toast(_title: &str, _text: &str, _file: String) {}

#[cfg(windows)]
fn desktop_toast(title: &str, text: &str, file: String) {
    use tauri_winrt_notification::Toast;
    let toast = Toast::new(APP_ID).title(title).text1(text).on_activated(move |_| {
        if !file.is_empty() {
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
    });
    STATE.set(Some(state.clone()));
    app.set_entries(state.entries.clone().into());
    app.set_jobs(state.jobs.clone().into());
    app.set_toasts(state.toasts.clone().into());

    let s = settings::load();
    state.watch.store(s.watch, Relaxed);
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
    app.on_quit(|| { let _ = slint::quit_event_loop(); });

    on!(app, on_download_tab, |st| {
        let tab = st.app.unwrap().get_tab();
        if !tab.url.is_empty() {
            st.add(&tab.url, &tab.title);
        }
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
    {
        register_app_name();
        // Windows 11 does not round the corners of a window without a frame unless you ask for it.
        let app = app.as_weak();
        let _ = slint::spawn_local(async move {
            use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
            if let Ok(w) = app.unwrap().window().winit_window().await {
                w.set_corner_preference(CornerPreference::Round);
            }
        });
    }

    if std::env::args().any(|a| a == "--sample") {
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

    let result = app.run();
    state.close_list();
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
        let dialog = rfd::FileDialog::new().set_title("Choose the save folder").set_directory(now);
        if let Some(folder) = dialog.pick_folder() {
            let folder = SharedString::from(folder.to_string_lossy().as_ref());
            let _ = app.upgrade_in_event_loop(move |a| a.invoke_folder_chosen(folder));
        }
    });
}
