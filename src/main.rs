#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod tab;

use slint::{Model, SharedString, Timer, TimerMode, VecModel};
use std::{rc::Rc, thread, time::Duration};

slint::include_modules!();

fn job(title: &str, progress: f32, state: JobState) -> Job {
    let mut job = Job { title: title.into(), progress, state, detail: SharedString::new() };
    job.detail = detail(&job);
    job
}

fn detail(job: &Job) -> SharedString {
    match job.state {
        JobState::Waiting => "Waiting".into(),
        JobState::Active => slint::format!("{:.0}%", job.progress * 100.0),
        JobState::Done => "Done".into(),
        JobState::Failed => "The video is private".into(),
    }
}

/// Step 1 only: moves the sample downloads. Step 2 replaces this with yt-dlp.
/// Returns false when there is no work left.
fn tick(jobs: &VecModel<Job>) -> bool {
    const PARALLEL: usize = 3;
    let mut active = 0;
    for (i, mut job) in jobs.iter().enumerate() {
        match job.state {
            JobState::Waiting if active < PARALLEL => job.state = JobState::Active,
            JobState::Active => {
                job.progress = (job.progress + 0.01).min(1.0);
                if job.progress >= 1.0 {
                    job.state = JobState::Done;
                }
            }
            _ => continue,
        }
        active += usize::from(job.state == JobState::Active);
        job.detail = detail(&job);
        jobs.set_row_data(i, job);
    }
    active > 0
}

fn main() -> Result<(), slint::PlatformError> {
    let app = App::new()?;
    let sample = std::env::args().any(|a| a == "--sample");
    app.set_note("Design preview. Tab detection is real, but downloads are simulated.".into());

    let jobs = Rc::new(VecModel::from(vec![
        job("How a mechanical watch works", 0.62, JobState::Active),
        job("Late night piano, one hour", 0.18, JobState::Active),
        job("Members only stream", 0.0, JobState::Failed),
        job("Building a cabin alone in the forest", 1.0, JobState::Done),
    ]));
    app.set_jobs(jobs.clone().into());

    // The timer runs only while there is work, so an idle window uses no processor time.
    let timer = Rc::new(Timer::default());
    let run: Rc<dyn Fn()> = {
        let jobs = jobs.clone();
        let timer = timer.clone();
        Rc::new(move || {
            let (jobs, weak) = (jobs.clone(), Rc::downgrade(&timer));
            timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
                if !tick(&jobs) {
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
            if let Some(url) = tab::normalize(&text) {
                add(&url);
                app.unwrap().set_link(SharedString::new());
            }
        }
    });
    app.on_act(move |i| {
        let i = i as usize;
        match jobs.row_data(i) {
            Some(old) if old.state == JobState::Failed => {
                jobs.set_row_data(i, job(&old.title, 0.0, JobState::Waiting));
                run();
            }
            Some(_) => drop(jobs.remove(i)),
            None => {}
        }
    });

    if sample {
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
                let found = watcher.poll();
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
