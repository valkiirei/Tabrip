#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod queue;
mod settings;
#[cfg_attr(not(windows), allow(dead_code))]
mod tab;
mod tools;

use queue::{Item, Queue};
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
        self.toasts.push(Toast { id, title: title.into(), text: text.into(), file: file.into(), error });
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
            self.queue.borrow_mut().clear_finished();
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
        let file = item.file.as_deref().filter(|_| item.state == JobState::Done);
        let (title, text) = match file {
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

    fn add(self: &Rc<Self>, url: &str, title: &str) {
        let s = self.settings();
        if !self.queue.borrow_mut().add(url, title, &s) {
            self.toast("Already in the queue", title, "", false);
        }
        self.refresh(true);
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
    });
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
        app.set_tab(TabInfo {
            title: "The quiet engineering of a paper airplane that flies for a minute".into(),
            url: "https://www.youtube.com/watch?v=sample".into(),
            site: "youtube.com".into(),
            is_video: true,
        });
    } else {
        watch_tabs(app.as_weak(), state.watch.clone());
    }

    let result = app.run();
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
                });
                if app.upgrade_in_event_loop(move |app| app.set_tab(info)).is_err() {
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
