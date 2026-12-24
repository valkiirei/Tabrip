#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;
#[cfg_attr(not(windows), allow(dead_code))]
mod tab;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, SharedString, Timer, TimerMode, VecModel};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::{rc::Rc, thread, time::Duration};

slint::include_modules!();

fn job(title: &str, progress: f32, state: JobState) -> Job {
    let mut job = Job { title: title.into(), progress, state, detail: SharedString::new() };
    job.detail = detail(&job);
    job
}

fn detail(job: &Job) -> SharedString {
    let percent = job.progress * 100.0;
    match job.state {
        JobState::Waiting => "Waiting".into(),
        JobState::Active => slint::format!("{percent:.0}%"),
        JobState::Paused => slint::format!("Paused at {percent:.0}%"),
        JobState::Done => "Done".into(),
        JobState::Failed => "The video is private".into(),
    }
}

/// Step 1 only: moves the sample downloads. Step 2 replaces this with yt-dlp.
/// Returns the number of downloads that run now.
fn tick(jobs: &VecModel<Job>, parallel: usize, auto_clear: bool) -> usize {
    let mut active = jobs.iter().filter(|j| j.state == JobState::Active).count();
    for (i, mut job) in jobs.iter().enumerate() {
        match job.state {
            JobState::Waiting if active < parallel => {
                job.state = JobState::Active;
                active += 1;
            }
            JobState::Active => {
                job.progress = (job.progress + 0.01).min(1.0);
                if job.progress >= 1.0 {
                    job.state = JobState::Done;
                    active -= 1;
                }
            }
            _ => continue,
        }
        job.detail = detail(&job);
        jobs.set_row_data(i, job);
    }
    if auto_clear {
        clear_finished(jobs);
    }
    active
}

fn clear_finished(jobs: &VecModel<Job>) {
    for i in (0..jobs.row_count()).rev() {
        if jobs.row_data(i).is_some_and(|j| j.state == JobState::Done) {
            jobs.remove(i);
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let app = App::new()?;
    let watch = Arc::new(AtomicBool::new(true));

    let apply = {
        let (app, watch) = (app.as_weak(), watch.clone());
        move |s: Settings| {
            watch.store(s.watch, Relaxed);
            app.unwrap().global::<Prefs>().set_s(s);
        }
    };
    apply(settings::load());
    let store = {
        let (app, watch) = (app.as_weak(), watch.clone());
        move || {
            let s = app.unwrap().global::<Prefs>().get_s();
            watch.store(s.watch, Relaxed);
            if let Err(e) = settings::save(&s) {
                eprintln!("The settings were not saved: {e}");
            }
        }
    };
    app.global::<Prefs>().on_save(store.clone());
    app.on_reset(move || {
        apply(settings::defaults());
        store();
    });

    app.on_drag({
        let app = app.as_weak();
        move || {
            app.unwrap().window().with_winit_window(|w| w.drag_window());
        }
    });
    app.on_minimize({
        let app = app.as_weak();
        move || app.unwrap().window().set_minimized(true)
    });
    app.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    // Windows 11 does not round the corners of a window without a frame unless you ask for it.
    #[cfg(windows)]
    {
        let app = app.as_weak();
        let _ = slint::spawn_local(async move {
            use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
            if let Ok(w) = app.unwrap().window().winit_window().await {
                w.set_corner_preference(CornerPreference::Round);
            }
        });
    }

    let jobs = Rc::new(VecModel::from(vec![
        job("How a mechanical watch works", 0.62, JobState::Active),
        job("Late night piano, one hour", 0.18, JobState::Paused),
        job("Members only stream", 0.0, JobState::Failed),
        job("Building a cabin alone in the forest", 1.0, JobState::Done),
    ]));
    app.set_jobs(jobs.clone().into());

    // The timer runs only while there is work, so an idle window uses no processor time.
    let timer = Rc::new(Timer::default());
    let run: Rc<dyn Fn()> = {
        let (app, jobs, timer) = (app.as_weak(), jobs.clone(), timer.clone());
        Rc::new(move || {
            let (app, jobs, weak) = (app.clone(), jobs.clone(), Rc::downgrade(&timer));
            timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
                let app = app.unwrap();
                let s = app.global::<Prefs>().get_s();
                let active = tick(&jobs, s.parallel as usize, s.auto_clear);
                app.set_running(active as i32);
                if active == 0 {
                    if let Some(t) = weak.upgrade() {
                        t.stop();
                    }
                }
            });
        })
    };
    run();

    let add: Rc<dyn Fn(&str)> = {
        let (jobs, run) = (jobs.clone(), run.clone());
        Rc::new(move |title| {
            jobs.insert(0, job(title, 0.0, JobState::Waiting));
            run();
        })
    };
    app.on_download_tab({
        let (app, add) = (app.as_weak(), add.clone());
        move || add(&app.unwrap().get_tab().title)
    });
    app.on_download_link({
        let app = app.as_weak();
        move |text| {
            let url = tab::normalize(&text);
            if let Some(url) = &url {
                add(url);
                app.unwrap().set_link(SharedString::new());
            }
            url.is_some()
        }
    });
    app.on_toggle({
        let (jobs, run) = (jobs.clone(), run.clone());
        move |i| {
            let Some(mut job) = jobs.row_data(i as usize) else { return };
            job.state = match job.state {
                JobState::Active | JobState::Waiting => JobState::Paused,
                JobState::Paused | JobState::Failed => JobState::Waiting,
                JobState::Done => return,
            };
            job.detail = detail(&job);
            jobs.set_row_data(i as usize, job);
            run();
        }
    });
    app.on_remove({
        let (jobs, run) = (jobs.clone(), run.clone());
        move |i| {
            if (i as usize) < jobs.row_count() {
                jobs.remove(i as usize);
                run();
            }
        }
    });
    app.on_clear_finished(move || clear_finished(&jobs));

    if std::env::args().any(|a| a == "--sample") {
        app.set_tab(TabInfo {
            title: "The quiet engineering of a paper airplane that flies for a minute".into(),
            url: "https://www.youtube.com/watch?v=sample".into(),
            site: "youtube.com".into(),
            is_video: true,
        });
    } else {
        let weak = app.as_weak();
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
                    if weak.upgrade_in_event_loop(move |app| app.set_tab(info)).is_err() {
                        return;
                    }
                }
                thread::sleep(Duration::from_millis(700));
            }
        });
    }

    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_obeys_the_limit_and_skips_paused() {
        let jobs = VecModel::from(vec![
            job("new", 0.0, JobState::Waiting),
            job("paused", 0.5, JobState::Paused),
            job("a", 0.99, JobState::Active),
            job("b", 0.1, JobState::Active),
        ]);
        assert_eq!(tick(&jobs, 2, false), 1); // "a" ends, and "new" waits for the next tick
        assert_eq!(jobs.row_data(0).unwrap().state, JobState::Waiting);
        assert_eq!(tick(&jobs, 2, true), 2);
        assert_eq!(jobs.row_count(), 3); // "a" is cleared
        assert_eq!(jobs.row_data(1).unwrap().progress, 0.5);
    }
}
