//! Runs yt-dlp for each download and keeps the list on the disk.

use crate::{JobState, Settings, settings, tools};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::{fs, thread};

#[derive(Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub preset: i32,
    pub folder: PathBuf,
    pub state: JobState,
    pub progress: f32,
    /// Speed and time left, or the reason for a failure.
    pub note: String,
    pub file: Option<PathBuf>,
    #[serde(skip)]
    process: Option<Child>,
    /// Changes at each start, so that late output from an old process is ignored.
    #[serde(skip)]
    run: u64,
}

impl Item {
    // On the same drive as the result, so that the last move is instant.
    fn parts(&self) -> PathBuf {
        self.folder.join(".tabrip").join(self.id.to_string())
    }

    fn stop(&mut self) {
        self.run += 1;
        if let Some(mut p) = self.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
    }

    fn delete_parts(&self) {
        let _ = fs::remove_dir_all(self.parts());
        let _ = fs::remove_dir(self.folder.join(".tabrip")); // works only when it is empty
    }
}

#[derive(Debug, PartialEq)]
enum Line {
    Start { streams: u32, title: String },
    Progress { part: f32, file: String, note: String },
    File(PathBuf),
}

enum Event {
    Line(Line),
    End(String),
}

pub struct Queue {
    pub items: Vec<Item>,
    events: Receiver<(u64, u64, Event)>,
    sender: Sender<(u64, u64, Event)>,
    /// Number of streams, and the file names that were seen, for each active item.
    streams: std::collections::HashMap<u64, (u32, Vec<String>)>,
    next_id: u64,
}

impl Queue {
    pub fn load() -> Self {
        let text = fs::read_to_string(Self::path()).unwrap_or_default();
        let mut items: Vec<Item> = serde_json::from_str(&text).unwrap_or_default();
        for i in &mut items {
            if matches!(i.state, JobState::Active | JobState::Waiting) {
                i.state = JobState::Paused;
            }
        }
        let (sender, events) = channel();
        let next_id = items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        Queue { items, events, sender, streams: Default::default(), next_id }
    }

    fn path() -> PathBuf {
        settings::data_dir().join("queue.json")
    }

    pub fn save(&self) {
        let text = serde_json::to_string(&self.items).unwrap();
        let done = fs::create_dir_all(settings::data_dir()).and_then(|_| fs::write(Self::path(), text));
        if let Err(e) = done {
            eprintln!("The queue was not saved: {e}");
        }
    }

    /// Returns false when the same video is already in work.
    pub fn add(&mut self, url: &str, title: &str, s: &Settings) -> bool {
        let same = |i: &Item| i.url == url && i.preset == s.preset;
        if self.items.iter().any(|i| same(i) && !matches!(i.state, JobState::Done | JobState::Failed)) {
            return false;
        }
        let item = Item {
            id: self.next_id,
            url: url.into(),
            title: title.into(),
            preset: s.preset,
            folder: s.folder.as_str().into(),
            state: JobState::Waiting,
            progress: 0.0,
            note: String::new(),
            file: None,
            process: None,
            run: 0,
        };
        self.next_id += 1;
        self.items.insert(0, item);
        true
    }

    pub fn toggle(&mut self, i: usize) {
        let Some(item) = self.items.get_mut(i) else { return };
        item.state = match item.state {
            JobState::Active | JobState::Waiting => JobState::Paused,
            JobState::Paused | JobState::Failed => JobState::Waiting,
            JobState::Done => return,
        };
        item.stop();
        item.note.clear();
    }

    /// Pauses everything, or resumes everything when nothing is in work.
    pub fn toggle_all(&mut self) {
        let busy = self.busy();
        for i in 0..self.items.len() {
            let working = matches!(self.items[i].state, JobState::Active | JobState::Waiting);
            if (busy && working) || (!busy && self.items[i].state == JobState::Paused) {
                self.toggle(i);
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.items.iter().any(|i| matches!(i.state, JobState::Active | JobState::Waiting))
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.items.len() {
            let mut item = self.items.remove(i);
            item.stop();
            item.delete_parts();
        }
    }

    pub fn clear_finished(&mut self) {
        self.items.retain(|i| i.state != JobState::Done);
    }

    /// Stops all work before the app closes. The partial files stay, so the user can resume.
    pub fn shut_down(&mut self) {
        for i in &mut self.items {
            if matches!(i.state, JobState::Active | JobState::Waiting) {
                i.state = JobState::Paused;
                i.stop();
            }
        }
        self.save();
    }

    /// Reads new output and starts the next downloads. Returns the ids that ended.
    pub fn tick(&mut self, s: &Settings) -> Vec<u64> {
        let mut ended = vec![];
        while let Ok((id, run, event)) = self.events.try_recv() {
            let Some(item) = self.items.iter_mut().find(|i| i.id == id && i.run == run) else { continue };
            match event {
                Event::Line(Line::Start { streams, title }) => {
                    item.title = title;
                    self.streams.insert(id, (streams, vec![]));
                }
                Event::Line(Line::Progress { part, file, note }) => {
                    let (streams, seen) = self.streams.entry(id).or_insert((1, vec![]));
                    if !seen.contains(&file) {
                        seen.push(file);
                    }
                    item.progress = overall(*streams, seen.len(), part);
                    item.note = if item.progress >= 1.0 { "Finishing".into() } else { note };
                }
                Event::Line(Line::File(path)) => item.file = Some(path),
                Event::End(error) => {
                    let ok = item.process.take().and_then(|mut p| p.wait().ok()).is_some_and(|s| s.success());
                    if ok && item.file.is_some() {
                        item.state = JobState::Done;
                        item.progress = 1.0;
                        item.note.clear();
                        item.delete_parts();
                    } else {
                        item.state = JobState::Failed;
                        item.note = error;
                    }
                    ended.push(id);
                }
            }
        }
        let mut active = self.items.iter().filter(|i| i.state == JobState::Active).count();
        // New items are at the top, so the oldest one that waits is at the bottom.
        for item in self.items.iter_mut().rev() {
            if active >= s.parallel as usize {
                break;
            }
            if item.state != JobState::Waiting {
                continue;
            }
            match start(item, s, &self.sender) {
                Ok(()) => {
                    item.state = JobState::Active;
                    item.note = "Starting".into();
                    active += 1;
                }
                Err(e) => {
                    item.state = JobState::Failed;
                    item.note = e;
                    ended.push(item.id);
                }
            }
        }
        ended
    }
}

/// The video is most of the work, and the sound comes second as a small file.
fn overall(streams: u32, seen: usize, part: f32) -> f32 {
    match (streams > 1, seen) {
        (true, 0 | 1) => part * 0.9,
        (true, _) => 0.9 + part * 0.1,
        _ => part,
    }
}

fn start(item: &mut Item, s: &Settings, sender: &Sender<(u64, u64, Event)>) -> Result<(), String> {
    let program = tools::yt_dlp().ok_or("yt-dlp is not installed")?;
    fs::create_dir_all(&item.folder).map_err(|e| format!("Cannot use the save folder: {e}"))?;
    item.run += 1;
    let mut process = tools::command(program)
        .args(arguments(item, s))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let (out, err) = (process.stdout.take().unwrap(), process.stderr.take().unwrap());
    item.process = Some(process);
    let (id, run, sender) = (item.id, item.run, sender.clone());
    thread::spawn(move || {
        let errors = thread::spawn(move || {
            lines(err).filter(|l| l.starts_with("ERROR:")).last().map_or("yt-dlp stopped".into(), |l| reason(&l))
        });
        for line in lines(out).filter_map(|l| parse(&l)) {
            let _ = sender.send((id, run, Event::Line(line)));
        }
        let _ = sender.send((id, run, Event::End(errors.join().unwrap_or_default())));
    });
    Ok(())
}

fn lines(from: impl std::io::Read) -> impl Iterator<Item = String> {
    BufReader::new(from).split(b'\n').map_while(Result::ok).map(|l| String::from_utf8_lossy(&l).trim_end().to_string())
}

fn arguments(item: &Item, s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = [
        "--ignore-config", "--no-playlist", "--encoding", "utf-8", "--color", "never",
        "--progress", "--newline", "--concurrent-fragments", "4", "--windows-filenames",
        "--progress-template",
        "download:@P|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(progress.filename)s",
        "--print", "before_dl:@S|%(requested_formats.1.format_id&2|1)s|%(title)s",
        "--print", "after_move:@F|%(filepath)s",
    ]
    .map(String::from)
    .to_vec();
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    let path = |p: &Path| p.to_string_lossy().to_string();

    add(&["-P", &format!("home:{}", path(&item.folder)), "-P", &format!("temp:{}", path(&item.parts()))]);
    let name = "%(title).150B [%(id)s].%(ext)s";
    if s.channel_folders {
        add(&["-o", &format!("%(uploader,extractor_key)s/{name}")]);
    } else {
        add(&["-o", name]);
    }
    if let Some(p) = tools::ffmpeg() {
        add(&["--ffmpeg-location", &path(&p)]);
    }
    if let Some(p) = tools::deno() {
        add(&["--js-runtimes", &format!("deno:{}", path(&p))]);
    }
    match item.preset {
        // Best quality. The MKV container also accepts thumbnails, which WebM does not.
        0 => add(&["--remux-video", "webm>mkv"]),
        // Files that play everywhere.
        1 => add(&["-S", "res:1080,vcodec:h264,acodec:aac", "--merge-output-format", "mp4"]),
        _ => add(&["-x", "--audio-format", ["mp3", "m4a", "best"][s.audio as usize], "--audio-quality", "0"]),
    }
    if s.details {
        add(&["--embed-metadata", "--embed-chapters", "--embed-thumbnail"]);
    }
    if s.subtitles && item.preset != 2 {
        add(&["--embed-subs", "--sub-langs", "en.*"]);
    }
    if s.skip_sponsors {
        add(&["--sponsorblock-remove", "sponsor"]);
    }
    add(&["--", &item.url]);
    a
}

fn parse(line: &str) -> Option<Line> {
    let (kind, rest) = line.split_once('|')?;
    match kind {
        "@S" => {
            let (streams, title) = rest.split_once('|')?;
            Some(Line::Start { streams: streams.parse().unwrap_or(1), title: title.into() })
        }
        "@F" => Some(Line::File(rest.into())),
        "@P" => {
            let mut f = rest.splitn(5, '|');
            let mut number = || f.next().and_then(|t| t.parse::<f64>().ok());
            let (got, total, speed, left) = (number(), number(), number(), number());
            let part = match (got, total) {
                (Some(g), Some(t)) if t > 0.0 => (g / t).clamp(0.0, 1.0) as f32,
                _ => 0.0,
            };
            let mut note = vec![];
            if let Some(b) = speed {
                note.push(format!("{}/s", size(b)));
            }
            if let Some(t) = left {
                note.push(format!("{} left", clock(t as u64)));
            }
            Some(Line::Progress { part, file: f.next()?.into(), note: note.join(", ") })
        }
        _ => None,
    }
}

fn size(bytes: f64) -> String {
    match bytes {
        b if b >= 1e6 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.0} KB", b / 1e3),
    }
}

fn clock(s: u64) -> String {
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// "ERROR: [youtube] abc: Private video. Sign in if..." becomes "Private video".
fn reason(line: &str) -> String {
    let t = line.trim_start_matches("ERROR:").trim();
    let t = if t.starts_with('[') { t.split_once(": ").map_or(t, |(_, r)| r) } else { t };
    let end = [". ", "; please report", " (caused by"].iter().filter_map(|e| t.find(e)).min().unwrap_or(t.len());
    let t = &t[..end];
    t.trim_end_matches('.').chars().take(140).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_yt_dlp_output() {
        assert_eq!(parse("@S|2|A | B"), Some(Line::Start { streams: 2, title: "A | B".into() }));
        assert_eq!(parse("@F|/x/a|b.mp4"), Some(Line::File("/x/a|b.mp4".into())));
        assert_eq!(
            parse("@P|50|200.0|2500000.0|75|a|b.part"),
            Some(Line::Progress { part: 0.25, file: "a|b.part".into(), note: "2.5 MB/s, 1:15 left".into() })
        );
        assert_eq!(
            parse("@P|50|NA|NA|NA|x"),
            Some(Line::Progress { part: 0.0, file: "x".into(), note: String::new() })
        );
        assert_eq!(parse("[download] text"), None);
        assert_eq!(reason("ERROR: [youtube] abc: Private video. Sign in if you can"), "Private video");
        assert_eq!(reason("ERROR: [generic] a: Unable to open: HTTP Error 404 (caused by <x>)"), "Unable to open: HTTP Error 404");
        assert_eq!(clock(3725), "1:02:05");
    }

    #[test]
    fn progress_never_goes_back_between_video_and_sound() {
        assert!(overall(2, 1, 1.0) <= overall(2, 2, 0.0));
        assert_eq!((overall(2, 2, 1.0), overall(1, 1, 0.5)), (1.0, 0.5));
    }

    #[test]
    fn address_cannot_become_an_option() {
        let s = settings::defaults();
        let mut q = Queue { items: vec![], events: channel().1, sender: channel().0, streams: Default::default(), next_id: 1 };
        assert!(q.add("https://a.b/--exec", "t", &s));
        assert!(!q.add("https://a.b/--exec", "t", &s));
        let a = arguments(&q.items[0], &s);
        assert_eq!(a[a.len() - 2..], ["--", "https://a.b/--exec"]);
    }
}
