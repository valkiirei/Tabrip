//! Runs yt-dlp for each download and keeps the list on the disk.

use crate::media::{self, Edit, Kind};
use crate::{Exact, JobState, Settings, preview, settings, tools, visual};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::{fs, thread};

#[derive(Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub preset: i32,
    /// The sound quality for the format Audio. 0 is the best.
    #[serde(default)]
    quality: i32,
    pub folder: PathBuf,
    pub state: JobState,
    pub progress: f32,
    /// Speed and time left, or the reason for a failure.
    pub note: String,
    pub file: Option<PathBuf>,
    /// Items that were added together from one playlist have the same number. 0 means no playlist.
    #[serde(default)]
    pub batch: u64,
    /// The position in the playlist, for the file name. 0 means no number.
    #[serde(default)]
    number: usize,
    /// Which video on the page to get. 1 is the first or only one.
    #[serde(default = "first")]
    pick: usize,
    /// The choices from the Exact tab. None is a normal one-click download.
    #[serde(default)]
    exact: Option<Exact>,
    /// The last messages of yt-dlp, for a problem report.
    #[serde(default)]
    pub log: String,
    #[serde(skip)]
    process: Option<Child>,
    /// Stops the work that comes after yt-dlp.
    #[serde(skip)]
    cancel: Arc<AtomicBool>,
    /// Changes at each start, so that late output from an old process is ignored.
    #[serde(skip)]
    run: u64,
}

/// The format "Music": a video with the cover and bars that follow the sound.
pub const MUSIC: i32 = 3;

/// The file sizes in the Exact tab and the editor, in megabytes.
pub const SIZES: [u32; 4] = [0, 10, 25, 50];

fn first() -> usize {
    1
}

/// A video to add to the queue.
#[derive(Clone, Default)]
pub struct Video {
    pub url: String,
    pub title: String,
    pub number: usize,
    pub pick: usize,
}

impl Item {
    // On the same drive as the result, so that the last move is instant.
    fn parts(&self) -> PathBuf {
        self.folder.join(".tabrip").join(self.id.to_string())
    }

    fn stop(&mut self) {
        self.run += 1;
        self.cancel.store(true, Relaxed);
        if let Some(mut p) = self.process.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
    }

    /// The download is not the final file: the app makes the result from it.
    fn converts(&self) -> bool {
        self.preset == MUSIC || self.exact.as_ref().is_some_and(|e| e.gif || e.fit > 0)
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
    Song { artist: String, title: String },
}

enum Event {
    Line(Line),
    /// The app makes the final file. The number is the part that is complete.
    Convert(f32),
    /// The reason for a failure, and the last messages.
    End(String, String),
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

    /// Adds videos at the top, in the given order. Returns how many are new. `playlist` is its title.
    pub fn add(&mut self, videos: &[Video], playlist: Option<&str>, exact: Option<&Exact>, s: &Settings) -> usize {
        let mut folder = PathBuf::from(s.folder.as_str());
        let numbered = playlist.is_some() && s.playlist_folders;
        if numbered {
            folder.push(folder_name(playlist.unwrap_or_default()));
        }
        let batch = if playlist.is_some() { self.next_id } else { 0 };
        let mut new = vec![];
        for v in videos {
            let same = |i: &Item| i.url == v.url && i.pick == v.pick && i.preset == s.preset && (s.preset != 2 || i.quality == s.quality) && i.exact.as_ref() == exact;
            if self.items.iter().any(|i| same(i) && !matches!(i.state, JobState::Done | JobState::Failed)) {
                continue;
            }
            new.push(Item {
                id: self.next_id,
                url: v.url.clone(),
                title: v.title.clone(),
                preset: s.preset,
                quality: s.quality,
                folder: folder.clone(),
                state: JobState::Waiting,
                progress: 0.0,
                note: String::new(),
                file: None,
                batch,
                number: if numbered { v.number } else { 0 },
                pick: v.pick,
                exact: exact.cloned(),
                log: String::new(),
                process: None,
                cancel: Default::default(),
                run: 0,
            });
            self.next_id += 1;
        }
        let count = new.len();
        self.items.splice(0..0, new);
        count
    }

    /// The number of saved and failed videos, when no other video of the playlist is left.
    pub fn batch_result(&self, batch: u64) -> Option<(usize, usize)> {
        let of = |state| self.items.iter().filter(|i| i.batch == batch && i.state == state).count();
        let left = of(JobState::Active) + of(JobState::Waiting) + of(JobState::Paused);
        (left == 0).then(|| (of(JobState::Done), of(JobState::Failed)))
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

    /// Clears saved items, but keeps those of a playlist until the full playlist is complete.
    pub fn auto_clear(&mut self) {
        let done: Vec<bool> = self.items.iter()
            .map(|i| i.state == JobState::Done && (i.batch == 0 || self.batch_result(i.batch).is_some()))
            .collect();
        let mut done = done.into_iter();
        self.items.retain(|_| !done.next().unwrap());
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
                    item.progress = overall(*streams, seen.len(), part) * if item.converts() { 0.3 } else { 1.0 };
                    item.note = if item.progress >= 1.0 { "Finishing".into() } else { note };
                }
                Event::Line(Line::File(path)) => item.file = Some(path),
                Event::Line(Line::Song { .. }) => {}
                Event::Convert(part) => {
                    item.progress = 0.3 + part * 0.69;
                    item.note = if item.preset == MUSIC { "making the music video" } else { "making the file" }.into();
                }
                Event::End(error, log) => {
                    item.log = log;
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
        // The lowest id is the oldest, or the first one of a playlist.
        while active < s.parallel as usize {
            let waiting = self.items.iter_mut().filter(|i| i.state == JobState::Waiting);
            let Some(item) = waiting.min_by_key(|i| i.id) else { break };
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
    item.file = None;
    item.cancel = Default::default();
    let (id, run, sender) = (item.id, item.run, sender.clone());
    let finish = Finish::new(item, s);
    thread::spawn(move || {
        let errors = thread::spawn(move || {
            let (mut error, mut log) = (None, std::collections::VecDeque::new());
            for line in lines(err) {
                if line.starts_with("ERROR:") {
                    error = Some(reason(&line));
                }
                log.push_back(line);
                if log.len() > 20 {
                    log.pop_front();
                }
            }
            (error.unwrap_or("yt-dlp stopped".into()), Vec::from(log).join("\n"))
        });
        let send = |event| { let _ = sender.send((id, run, event)); };
        let (mut file, mut song) = (None, Default::default());
        for line in lines(out).filter_map(|l| parse(&l)) {
            match line {
                Line::File(f) => file = Some(f),
                Line::Song { artist, title } => song = (artist, title),
                line => send(Event::Line(line)),
            }
        }
        let (mut error, mut log) = errors.join().unwrap_or_default();
        if let Some(file) = file {
            match finish.run(&file, song, &|part| send(Event::Convert(part))) {
                Ok(file) => send(Event::Line(Line::File(file))),
                Err(e) => {
                    log = format!("{log}\n{e}");
                    error = e;
                }
            }
        }
        send(Event::End(error, log));
    });
    Ok(())
}

/// The work after yt-dlp, with a copy of everything that it needs.
struct Finish {
    preset: i32,
    converts: bool,
    exact: Exact,
    style: visual::Style,
    parts: PathBuf,
    folder: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Finish {
    fn new(item: &Item, s: &Settings) -> Self {
        Finish {
            preset: item.preset,
            converts: item.converts(),
            exact: item.exact.clone().unwrap_or_default(),
            style: visual::Style { ring: s.ring, tall: s.tall },
            parts: item.parts(),
            folder: item.folder.clone(),
            cancel: item.cancel.clone(),
        }
    }

    fn run(&self, file: &Path, (artist, title): (String, String), report: &dyn Fn(f32)) -> Result<PathBuf, String> {
        let text = |e: std::io::Error| format!("Cannot save the file: {e}");
        let mut result = file.to_path_buf();
        if self.converts {
            result = self.folder.join(file.strip_prefix(self.parts.join("out")).unwrap_or(file));
            fs::create_dir_all(result.parent().unwrap_or(&self.folder)).map_err(text)?;
            let megabytes = SIZES[self.exact.fit as usize % SIZES.len()];
            let small = |f: &Path| fs::metadata(f).is_ok_and(|m| m.len() <= megabytes as u64 * 1_000_000);
            if self.preset == MUSIC {
                result.set_extension("mp4");
                let (cover, (artist, title)) = (file.with_extension("jpg"), song_names(&artist, &title));
                let song = visual::Song { sound: file, cover: cover.is_file().then_some(&cover), title: &title, artist: &artist };
                visual::render(&song, self.style, &self.parts.join("text"), &result, report, &self.cancel)?;
            } else if self.exact.gif {
                let seconds = media::probe(file)?.seconds;
                if seconds > 61.0 {
                    return Err("A GIF can be 60 seconds or less. Choose a shorter part".into());
                }
                result.set_extension("gif");
                media::export(file, &result, &Edit { kind: Kind::Gif, ..Default::default() }, report, &self.cancel)?;
            } else if small(file) {
                fs::rename(file, &result).map_err(text)?;
            } else {
                result.set_extension("mp4");
                media::export(file, &result, &Edit { megabytes, ..Default::default() }, report, &self.cancel)?;
            }
        }
        if self.exact.transcript {
            // yt-dlp puts one subtitle file for each language next to the video: "name.en.srt".
            let stem = file.file_stem().unwrap_or_default().to_string_lossy().to_string();
            for f in fs::read_dir(file.parent().unwrap_or(file)).map_err(text)?.flatten().map(|f| f.path()) {
                let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
                if let Some(language) = name.strip_prefix(&stem).and_then(|n| n.strip_suffix(".srt")) {
                    let words = media::transcript(&String::from_utf8_lossy(&fs::read(&f).map_err(text)?));
                    let to = result.with_file_name(format!("{}{language}.txt", result.file_stem().unwrap_or_default().to_string_lossy()));
                    fs::write(to, words).map_err(text)?;
                    let _ = fs::remove_file(&f);
                }
            }
        }
        Ok(result)
    }
}

/// "Band - Song (Official Video)" becomes ("Band", "Song").
fn song_names(artist: &str, title: &str) -> (String, String) {
    let mut t = title.trim().to_string();
    while let Some(start) = t.rfind(['(', '[']).filter(|_| t.ends_with([')', ']'])) {
        let inside = t[start..].to_lowercase();
        let extra = ["official", "video", "audio", "lyric", "visuali", "remaster", "4k", "hd", "hq"];
        if start == 0 || !extra.iter().any(|w| inside.contains(w)) {
            break;
        }
        t = t[..start].trim_end().to_string();
    }
    let artist = artist.trim().trim_end_matches(" - Topic");
    match [" - ", " – ", " — "].iter().find_map(|d| t.split_once(d)) {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => (a.trim().into(), b.trim().into()),
        _ => (artist.into(), t),
    }
}

pub fn lines(from: impl std::io::Read) -> impl Iterator<Item = String> {
    BufReader::new(from).split(b'\n').map_while(Result::ok).map(|l| String::from_utf8_lossy(&l).trim_end().to_string())
}

fn arguments(item: &Item, s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = [
        "--ignore-config", "--no-playlist", "--encoding", "utf-8", "--color", "never",
        "--progress", "--newline", "--windows-filenames",
        "--progress-template",
        "download:@P|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(progress.filename)s",
        "--print", "before_dl:@S|%(requested_formats.1.format_id&2|1)s|%(title)s",
        "--print", "after_move:@A|%(artist,uploader|)s|%(track,title)s",
        "--print", "after_move:@F|%(filepath)s",
    ]
    .map(String::from)
    .to_vec();
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    let path = |p: &Path| p.to_string_lossy().to_string();

    add(&["-P", &format!("home:{}", path(&if item.converts() { item.parts().join("out") } else { item.folder.clone() })), "-P", &format!("temp:{}", path(&item.parts()))]);
    let number = if item.number > 0 { format!("{:03} ", item.number) } else { String::new() };
    let exact = item.exact.clone().unwrap_or_default();
    let trim = exact.start > 0.0 || exact.end > 0.0;
    // Another part of the same video must not replace the first one.
    let times = |t: f32| clock(t as u64).replace(':', ".");
    let part = match (trim, exact.end > 0.0) {
        (true, true) => format!(" ({}-{})", times(exact.start), times(exact.end)),
        (true, false) => format!(" ({}-end)", times(exact.start)),
        _ => String::new(),
    };
    let part = match (item.preset == MUSIC, exact.fit) {
        (true, _) => format!("{part} (music)"),
        (_, 1..) => format!("{part} ({} MB)", SIZES[exact.fit as usize % SIZES.len()]),
        _ => part,
    };
    let name = &format!("{number}%(title).150B{part} [%(id)s].%(ext)s");
    // Without this, a page with many videos would download all of them.
    add(&["--playlist-items", &item.pick.to_string()]);
    if s.channel_folders && item.number == 0 {
        add(&["-o", &format!("%(uploader,extractor_key)s/{name}")]);
    } else {
        add(&["-o", name]);
    }
    add(&source(s).iter().map(String::as_str).collect::<Vec<_>>());
    add(&format(item.preset, item.quality, &exact, s).iter().map(String::as_str).collect::<Vec<_>>());
    let choice = |value: i32| if s.advanced { value as usize } else { 0 };
    add(&["--concurrent-fragments", if s.advanced { ["1", "4", "8", "16"][s.parts as usize] } else { "4" }]);
    match choice(s.speed) {
        0 => {}
        n => add(&["--limit-rate", ["", "1M", "5M", "10M"][n]]),
    }
    let sound = matches!(item.preset, 2 | MUSIC);
    if item.preset == MUSIC {
        add(&["--write-thumbnail", "--convert-thumbnails", "jpg"]);
    } else if s.details && !exact.gif && exact.fit == 0 {
        add(&["--embed-metadata", "--embed-chapters", "--embed-thumbnail"]);
    }
    if s.music_tags && item.preset == 2 {
        // The artist and the title from "Artist - Title (Official Video)", and a square cover.
        add(&["--parse-metadata", r"title:(?i)(?P<meta_artist>.+?) [-–—] (?P<meta_title>.+?)(?:\s*[(\[][^)\]]*(?:official|video|audio|lyric|visuali|remaster|4k|hd|hq)[^)\]]*[)\]])*$"]);
        // yt-dlp converts only to another type, and no site sends PNG. So the cover is always made square.
        add(&["--convert-thumbnails", "png", "--ppa", r#"ThumbnailsConvertor+ffmpeg_o:-vf "crop=min(iw\\,ih):min(iw\\,ih)""#]);
    }
    let languages: Vec<_> = exact.languages.split([',', ' ']).filter(|l| !l.is_empty()).collect();
    if !languages.is_empty() {
        let known = languages.iter().map(|l| format!("{l}.*,{l}")).collect::<Vec<_>>().join(",");
        if exact.transcript {
            // Automatic subtitles have many translations, so ask only for the exact language.
            add(&["--write-subs", "--write-auto-subs", "--convert-subs", "srt", "--sub-langs", &languages.join(",")]);
        } else if !sound && !exact.gif && exact.fit == 0 {
            add(&["--embed-subs", "--sub-langs", &known]);
        } else {
            add(&["--write-subs", "--convert-subs", "srt", "--sub-langs", &known]);
        }
    } else if s.subtitles && !sound {
        add(&["--embed-subs", "--sub-langs", "en.*"]);
    }
    let cuts: Vec<_> = [
        (exact.sponsors || s.skip_sponsors, "sponsor"), (exact.promotion, "selfpromo"), (exact.reminders, "interaction"),
        (exact.intros, "intro,outro"), (exact.talking, "music_offtopic"),
    ].iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect();
    if !cuts.is_empty() {
        add(&["--sponsorblock-remove", &cuts.join(",")]);
    }
    if trim {
        let end = if exact.end > 0.0 { format!("{:.2}", exact.end) } else { "inf".into() };
        add(&["--download-sections", &format!("*{:.2}-{end}", exact.start), "--force-keyframes-at-cuts"]);
    }
    if exact.chapters && !item.converts() {
        add(&["--split-chapters", "-o", &format!("chapter:{number}%(title).120B [%(id)s]/%(section_number)02d %(section_title).100B.%(ext)s")]);
    }
    if s.advanced {
        add(&words(&s.extra).iter().map(String::as_str).collect::<Vec<_>>());
    }
    add(&["--", &item.url]);
    a
}

/// Where the tools are, and the sign-in.
pub fn source(s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    let path = |p: &Path| p.to_string_lossy().to_string();
    if let Some(p) = tools::ffmpeg() {
        add(&["--ffmpeg-location", &path(&p)]);
    }
    if let Some(p) = tools::deno() {
        add(&["--js-runtimes", &format!("deno:{}", path(&p))]);
    }
    if s.advanced && s.cookies {
        add(&["--cookies-from-browser", "firefox"]);
    }
    a
}

/// Which formats to get, and the type of the file.
fn format(preset: i32, quality: i32, exact: &Exact, s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    // Advanced settings count only while the advanced mode is on.
    let choice = |value: i32| if s.advanced { value as usize } else { 0 };
    if preset == MUSIC {
        add(&["-f", "ba[ext=m4a]/ba/b"]);
    } else if exact.gif {
        add(&["-S", "res:480"]);
    } else if exact.fit > 0 && preset != 2 {
        // Chats play MP4 files.
        add(&["-S", "res:1080,vcodec:h264,acodec:aac", "--merge-output-format", "mp4", "--remux-video", "mp4"]);
    } else if preset == 2 {
        let quality = quality.clamp(0, 3) as usize;
        add(&["-x", "--audio-format", ["mp3", "m4a", "best"][s.audio as usize], "--audio-quality", ["0", "192K", "128K", "64K"][quality]]);
        // "Original" is not converted, so get a smaller version from the site if it has one.
        if s.audio == 2 && quality > 0 {
            add(&["-S", ["", "abr:200", "abr:135", "abr:72"][quality]]);
        }
    } else {
        let compatible = preset == 1; // 1080p files must play everywhere
        let mut sort = vec![];
        match ["", "2160", "1440", "720", "480"][choice(s.resolution)] {
            _ if compatible => sort.push("res:1080".into()),
            "" => {}
            r => sort.push(format!("res:{r}")),
        }
        if choice(s.frame_rate) == 1 {
            sort.push("fps:30".into());
        }
        match ["", "h264", "vp9", "av01"][choice(s.codec)] {
            "" if compatible => sort.push("vcodec:h264,acodec:aac".into()),
            "" => {}
            c => sort.push(format!("vcodec:{c}")),
        }
        if !sort.is_empty() {
            add(&["-S", &sort.join(",")]);
        }
        match ["", "mp4", "mkv"][choice(s.container)] {
            "" if compatible => add(&["--merge-output-format", "mp4"]),
            // The MKV container also accepts thumbnails, which WebM does not.
            "" => add(&["--remux-video", "webm>mkv"]),
            c => add(&["--merge-output-format", c, "--remux-video", c]),
        }
    }
    a
}

/// What yt-dlp knows about a video before the download.
#[derive(Debug, Default, PartialEq)]
pub struct Details {
    pub title: String,
    pub seconds: f32,
    pub size: String,
    pub chapters: usize,
    pub languages: Vec<String>,
}

/// Starts yt-dlp to get the details. The caller keeps the process, to stop it when they are not needed.
pub fn details(url: &str, s: &Settings, end: impl FnOnce(Result<Details, String>) + Send + 'static) -> Result<Child, String> {
    let program = tools::yt_dlp().ok_or("yt-dlp is not installed")?;
    let mut child = tools::command(program)
        .args(["--ignore-config", "--no-playlist", "--playlist-items", "1", "--encoding", "utf-8", "--color", "never"])
        .args(source(s)).args(format(s.preset, s.quality, &Exact::default(), s))
        .args(["--print", DETAILS, "--", url])
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    thread::spawn(move || {
        let error = thread::spawn(move || lines(err).filter(|l| l.starts_with("ERROR:")).last().map(|l| reason(&l)));
        let found = lines(out).find_map(|l| parse_details(&l));
        end(found.ok_or_else(|| error.join().ok().flatten().unwrap_or("No details found".into())));
    });
    Ok(child)
}

const DETAILS: &str = "@D\t%(duration|0)s\t%(filesize,filesize_approx|0)s\t%(chapters.:.title|[])j\t%(subtitles|{})j\t%(title)s";

fn parse_details(line: &str) -> Option<Details> {
    let f: Vec<&str> = line.splitn(6, '\t').collect();
    let ["@D", seconds, bytes, chapters, subtitles, title] = f[..] else { return None };
    let list = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap_or_default();
    let bytes: f64 = bytes.parse().unwrap_or(0.0);
    Some(Details {
        title: title.into(),
        seconds: seconds.parse().unwrap_or(0.0),
        size: if bytes > 0.0 { size(bytes) } else { String::new() },
        chapters: list(chapters).as_array().map_or(0, Vec::len),
        languages: list(subtitles).as_object().map(|o| o.keys().filter(|k| *k != "live_chat").cloned().collect()).unwrap_or_default(),
    })
}

/// Splits at spaces, but keeps text in double quotes together. A Windows path keeps its backslashes.
fn words(text: &str) -> Vec<String> {
    let (mut all, mut word, mut quoted) = (vec![], None::<String>, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => all.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    all.extend(word);
    all
}

/// A playlist title as a safe Windows folder name.
pub fn folder_name(title: &str) -> String {
    let safe = |c: char| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c };
    let name: String = title.chars().map(safe).take(100).collect();
    let name = name.trim().trim_end_matches(['.', ' ']);
    let base = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")));
    if name.is_empty() || device { format!("Playlist {name}").trim_end().to_string() } else { name.to_string() }
}

fn parse(line: &str) -> Option<Line> {
    let (kind, rest) = line.split_once('|')?;
    match kind {
        "@S" => {
            let (streams, title) = rest.split_once('|')?;
            Some(Line::Start { streams: streams.parse().unwrap_or(1), title: title.into() })
        }
        "@F" => Some(Line::File(rest.into())),
        "@A" => rest.split_once('|').map(|(artist, title)| Line::Song { artist: artist.into(), title: title.into() }),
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
        b if b >= 1e9 => format!("{:.2} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.0} KB", b / 1e3),
    }
}

pub fn clock(s: u64) -> String {
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// "ERROR: [youtube] abc: Private video. Sign in if..." becomes "Private video".
pub fn reason(line: &str) -> String {
    let t = line.trim_start_matches("ERROR:").trim();
    let t = if t.starts_with('[') { t.split_once(": ").map_or(t, |(_, r)| r) } else { t };
    let end = [". ", "; please report", " (caused by"].iter().filter_map(|e| t.find(e)).min().unwrap_or(t.len());
    let t = &t[..end];
    t.trim_end_matches('.').chars().take(140).collect()
}

/// What the user can do about a failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fix {
    None,
    SignIn,
    Update,
    Tools,
}

/// A text that normal people understand, and a fix. Unknown reasons keep the text of yt-dlp.
pub fn explain(reason: &str) -> (&str, Fix) {
    let t = reason.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["not a bot", "confirm your age", "age-restricted", "login required", "log in", "sign in", "private video", "members-only", "only available for registered"]) {
        ("This video needs you to be signed in", Fix::SignIn)
    } else if has(&["not installed"]) {
        ("A download tool is missing", Fix::Tools)
    } else if has(&["no space left", "not enough space", "errno 28", "disk full"]) {
        ("The disk is full. Make some space, then try again", Fix::None)
    } else if has(&["getaddrinfo", "name resolution", "timed out", "connection refused", "network is unreachable", "connection reset", "failed to resolve"]) {
        ("No connection to the site. Check your internet, then try again", Fix::None)
    } else if has(&["not available in your country", "geo restrict", "geo-restrict"]) {
        ("This video is blocked in your country", Fix::None)
    } else if has(&["video unavailable", "has been removed", "no longer available", "http error 404", "does not exist"]) {
        ("This video does not exist or was removed", Fix::None)
    } else if has(&["unsupported url"]) {
        ("This site or page is not supported", Fix::None)
    } else if has(&["drm"]) {
        ("This video is protected and cannot be downloaded", Fix::None)
    } else if has(&["http error 403", "http error 429", "unable to extract", "signature", "player response", "nsig", "requested format is not available", "yt-dlp stopped"]) {
        ("The site changed. An update often fixes this", Fix::Update)
    } else {
        (reason, Fix::None)
    }
}

/// Files that were saved before, also when they are no longer in the queue.
#[derive(Default)]
pub struct History(Vec<(String, i32, PathBuf)>);

impl History {
    fn path() -> PathBuf {
        settings::data_dir().join("history.json")
    }

    pub fn load() -> Self {
        History(fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
    }

    fn key(url: &str) -> &str {
        preview::id(url).unwrap_or(url)
    }

    /// Remembers a normal download. A cut part or a GIF is not the full video.
    pub fn add(&mut self, item: &Item) {
        let (Some(file), None) = (&item.file, &item.exact) else { return };
        let key = Self::key(&item.url);
        self.0.retain(|(k, p, _)| k != key || *p != item.preset);
        self.0.push((key.into(), item.preset, file.clone()));
        let done = serde_json::to_string(&self.0).map(|t| fs::write(Self::path(), t));
        if !matches!(done, Ok(Ok(()))) {
            eprintln!("The history was not saved");
        }
    }

    /// The file, if the user has this video in the same kind of format and did not delete it.
    pub fn find(&self, url: &str, preset: i32) -> Option<&Path> {
        // Best and 1080p are both the video.
        let kind = |p: i32| p.max(1);
        self.0.iter().rev().find(|(k, p, f)| k == Self::key(url) && kind(*p) == kind(preset) && f.is_file()).map(|(_, _, f)| f.as_path())
    }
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

    fn queue() -> Queue {
        let (sender, events) = channel();
        Queue { items: vec![], events, sender, streams: Default::default(), next_id: 1 }
    }

    fn video(url: &str, number: usize) -> Video {
        Video { url: url.into(), title: "t".into(), number, pick: 1 }
    }

    #[test]
    fn address_cannot_become_an_option() {
        let s = settings::defaults();
        let mut q = queue();
        let v = [video("https://a.b/--exec", 0)];
        assert_eq!((q.add(&v, None, None, &s), q.add(&v, None, None, &s)), (1, 0));
        let a = arguments(&q.items[0], &s);
        assert_eq!(a[a.len() - 2..], ["--", "https://a.b/--exec"]);
    }

    #[test]
    fn playlist_keeps_its_order_and_reports_once() {
        let s = settings::defaults();
        let mut q = queue();
        q.add(&[video("https://a.b/old", 0)], None, None, &s);
        assert_eq!(q.add(&[video("https://a.b/1", 1), video("https://a.b/2", 2)], Some("Mix: a/b"), None, &s), 2);
        let urls: Vec<_> = q.items.iter().map(|i| &i.url[12..]).collect();
        assert_eq!(urls, ["1", "2", "old"]);
        assert!(q.items[0].id < q.items[1].id && q.items[0].folder.ends_with("Mix_ a_b"));
        assert!(arguments(&q.items[1], &s).contains(&"002 %(title).150B [%(id)s].%(ext)s".to_string()));
        let batch = q.items[0].batch;
        q.items[0].state = JobState::Done;
        assert_eq!(q.batch_result(batch), None);
        q.auto_clear();
        assert_eq!(q.items.len(), 3);
        q.items[1].state = JobState::Failed;
        assert_eq!(q.batch_result(batch), Some((1, 1)));
    }

    #[test]
    fn advanced_settings_count_only_in_advanced_mode() {
        let mut s = settings::defaults();
        (s.codec, s.container, s.resolution, s.speed, s.extra) = (3, 1, 1, 2, r#"--a "b c" C:\d"#.into());
        let mut q = queue();
        q.add(&[video("https://a.b/1", 0)], None, None, &s);
        let off = arguments(&q.items[0], &s);
        assert!(!off.iter().any(|a| a == "-S" || a == "--limit-rate" || a == "--a"));
        s.advanced = true;
        let on = arguments(&q.items[0], &s).join("|");
        for part in ["|-S|res:2160,vcodec:av01|", "|--remux-video|mp4|", "|--limit-rate|5M|", r"|--a|b c|C:\d|--|https://a.b/1"] {
            assert!(on.contains(part), "{part} in {on}");
        }
    }

    #[test]
    fn exact_choices_become_options() {
        let mut s = settings::defaults();
        let mut q = queue();
        let e = Exact { start: 5.0, end: 65.5, languages: "en, es".into(), intros: true, chapters: true, ..Default::default() };
        q.add(&[video("https://a.b/1", 0)], None, Some(&e), &s);
        let a = arguments(&q.items[0], &s).join("|");
        for part in ["|*5.00-65.50|", " (0:05-1:05) ".replace(':', ".").as_str(), "|en.*,en,es.*,es|", "|--sponsorblock-remove|intro,outro|", "|--split-chapters|"] {
            assert!(a.contains(part), "{part} in {a}");
        }
        let e = Exact { fit: 1, ..Default::default() };
        assert_eq!(q.add(&[video("https://a.b/1", 0)], None, Some(&e), &s), 1);
        assert!(q.items[0].converts() && arguments(&q.items[0], &s).iter().any(|a| a.starts_with("home:") && a.ends_with("out")));
        s.preset = MUSIC;
        q.add(&[video("https://a.b/1", 0)], None, None, &s);
        assert!(arguments(&q.items[0], &s).join("|").contains("|--write-thumbnail|"));
    }

    #[test]
    fn audio_quality_stays_with_the_download() {
        let mut s = settings::defaults();
        (s.preset, s.quality) = (2, 2);
        let mut q = queue();
        q.add(&[video("https://a.b/1", 0)], None, None, &s);
        (s.quality, s.audio) = (0, 2);
        let a = arguments(&q.items[0], &s).join("|");
        assert!(a.contains("|--audio-quality|128K|") && a.contains("|abr:135|"), "{a}");
        assert_eq!(q.add(&[video("https://a.b/1", 0)], None, None, &s), 1);
    }

    /// Real downloads. PAGE is the address of a page with one video:
    /// PAGE=http://127.0.0.1:8000/page.html cargo test real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_downloads() {
        let page = std::env::var("PAGE").unwrap();
        let dir = std::env::temp_dir().join(format!("tabrip-real-{}", std::process::id()));
        let mut s = settings::defaults();
        s.folder = dir.to_string_lossy().as_ref().into();
        s.parallel = 5;
        s.music_tags = true;
        let mut q = queue();
        let e = Exact::default;
        for (preset, exact) in [
            (0, None), (2, None), (3, None),
            (0, Some(Exact { start: 2.0, end: 5.0, ..e() })), (0, Some(Exact { gif: true, start: 1.0, end: 3.0, ..e() })),
            (0, Some(Exact { fit: 1, ..e() })), (0, Some(Exact { transcript: true, languages: "en".into(), ..e() })),
        ] {
            s.preset = preset;
            q.add(&[video(&page, 0)], None, exact.as_ref(), &s);
        }
        let start = std::time::Instant::now();
        while q.busy() && start.elapsed().as_secs() < 90 {
            q.tick(&s);
            thread::sleep(std::time::Duration::from_millis(50));
        }
        for i in &q.items {
            println!("{} {:?} {} {} {:?}", i.preset, i.state, i.note, i.log, i.file.as_ref().map(|f| f.file_name().unwrap().to_owned()));
        }
        println!("{dir:?}");
        assert!(q.items.iter().all(|i| i.state == JobState::Done && i.file.as_ref().is_some_and(|f| f.is_file())));
        assert!(!dir.join(".tabrip").exists(), "partial files are left");
    }

    #[test]
    fn cleans_song_names() {
        let is = |a: &str, t: &str, x: &str, y: &str| assert_eq!(song_names(a, t), (x.into(), y.into()));
        is("BandVEVO", "Band - Song (Live) (Official Video) [4K]", "Band", "Song (Live)");
        is("Band - Topic", "Song", "Band", "Song");
        is("Band", "(Official)", "Band", "(Official)");
    }

    #[test]
    fn reads_details() {
        let d = parse_details("@D\t63.5\t2500000\t[\"a\", \"b\"]\t{\"en\": [], \"live_chat\": []}\tA\tB").unwrap();
        assert_eq!((d.seconds, d.size.as_str(), d.chapters, d.languages.len(), d.title.as_str()), (63.5, "2.5 MB", 2, 1, "A\tB"));
    }

    #[test]
    fn explains_failures() {
        assert_eq!(explain("Sign in to confirm you’re not a bot").1, Fix::SignIn);
        assert_eq!(explain("Unable to download video data: HTTP Error 403: Forbidden").1, Fix::Update);
        assert_eq!(explain("Something else"), ("Something else", Fix::None));
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name("..\\a/b?. "), ".._a_b_");
        assert_eq!((folder_name(".."), folder_name("con.x")), ("Playlist".into(), "Playlist con.x".into()));
    }

    #[test]
    fn reads_a_queue_from_an_older_version() {
        let old = r#"[{"id":2,"url":"u","title":"t","preset":0,"folder":"f","state":"Done","progress":1.0,"note":"","file":null}]"#;
        let items: Vec<Item> = serde_json::from_str(old).unwrap();
        assert_eq!((items[0].pick, items[0].batch), (1, 0));
    }
}
