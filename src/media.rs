//! Runs ffmpeg: file details, exports from the editor, and the last step of some downloads.

use crate::{queue::lines, tools};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::{fs, thread};

pub fn ffmpeg() -> Result<Command, String> {
    let mut c = tools::command(tools::ffmpeg().ok_or("ffmpeg is not installed")?);
    c.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
    Ok(c)
}

/// Some sites give a file only with the headers that yt-dlp used. They go before the `-i` of an address.
pub fn headers(c: &mut Command, headers: &str) {
    if !headers.is_empty() {
        c.args(["-headers", headers]);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Info {
    pub seconds: f64,
    pub width: u32,
    pub height: u32,
    pub sound: bool,
}

pub fn probe(file: &Path) -> Result<Info, String> {
    let program = tools::ffmpeg().ok_or("ffmpeg is not installed")?;
    let program = program.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    let out = tools::command(program)
        .args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("format=duration:stream=codec_type,width,height:stream_disposition=attached_pic")
        .arg(file).output().map_err(|e| format!("Cannot read the file: {e}"))?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let mut info = Info { seconds: v["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), ..Info::default() };
    for s in v["streams"].as_array().into_iter().flatten() {
        match s["codec_type"].as_str() {
            Some("audio") => info.sound = true,
            Some("video") if s["disposition"]["attached_pic"] != 1 && info.width == 0 => {
                info.width = s["width"].as_u64().unwrap_or(0) as u32;
                info.height = s["height"].as_u64().unwrap_or(0) as u32;
            }
            _ => {}
        }
    }
    if info.seconds > 0.0 { Ok(info) } else { Err("This is not a video or sound file".into()) }
}

/// Runs ffmpeg and reports the part that is complete, from 0 to 1.
fn run(mut c: Command, seconds: f64, report: &dyn Fn(f32), cancel: &AtomicBool) -> Result<(), String> {
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("Cannot start ffmpeg: {e}"))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    // The last line alone often says only "I/O error". The lines before it hold the cause.
    let error = thread::spawn(move || {
        let all: Vec<String> = lines(err).collect();
        all[all.len().saturating_sub(3)..].join(" / ")
    });
    for line in lines(out) {
        if cancel.load(Relaxed) {
            let _ = child.kill();
            break;
        }
        if let Some(t) = line.strip_prefix("out_time_us=").and_then(|t| t.parse::<f64>().ok()) {
            report((t / 1e6 / seconds).clamp(0.0, 1.0) as f32);
        }
    }
    let done = child.wait().is_ok_and(|s| s.success());
    let error = error.join().unwrap_or_default();
    if cancel.load(Relaxed) { Err("Stopped".into()) } else if done { Ok(()) } else { Err(if error.is_empty() { "ffmpeg stopped".into() } else { error }) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Video,
    Gif,
    Sound,
}

/// One export. The defaults change nothing.
#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub start: f64,
    pub end: f64,
    /// Remove the selected part, and keep the rest.
    pub remove: bool,
    /// 0 keeps the shape, 1 is square, 2 is tall (9:16).
    pub shape: i32,
    pub mute: bool,
    pub kind: Kind,
    /// The largest file size in megabytes. 0 means no limit.
    pub megabytes: u32,
}

/// The parts of the input to keep. An `end` of 0 means the end of the file.
fn parts(e: &Edit, seconds: f64) -> Vec<(f64, f64)> {
    let end = if e.end <= 0.0 { seconds } else { e.end.min(seconds) };
    let start = e.start.clamp(0.0, end);
    let keep = if e.remove { vec![(0.0, start), (end, seconds)] } else { vec![(start, end)] };
    keep.into_iter().filter(|(a, b)| b - a > 0.04).collect()
}

/// The video bits for each second and the largest height that looks good with them.
fn budget(megabytes: u32, seconds: f64, sound: bool) -> Result<(u32, u32), String> {
    // 4% is for the container. A file that is a little too large has no use.
    let total = megabytes as f64 * 8e6 * 0.96 / seconds;
    let video = total - if sound { 96e3 } else { 0.0 };
    match video as i64 {
        ..60_000 => Err(format!("This is too long for {megabytes} MB. Choose a shorter part")),
        v @ ..300_000 => Ok((v as u32, 240)),
        v @ ..700_000 => Ok((v as u32, 360)),
        v @ ..1_600_000 => Ok((v as u32, 480)),
        v @ ..4_000_000 => Ok((v as u32, 720)),
        v => Ok((v.min(20_000_000) as u32, 1080)),
    }
}

pub fn extension(kind: Kind) -> &'static str {
    match kind {
        Kind::Video => "mp4",
        Kind::Gif => "gif",
        Kind::Sound => "mp3",
    }
}

pub fn export(input: &Path, output: &Path, e: &Edit, report: &dyn Fn(f32), cancel: &AtomicBool) -> Result<(), String> {
    let info = probe(input)?;
    let keep = parts(e, info.seconds);
    let seconds: f64 = keep.iter().map(|(a, b)| b - a).sum();
    let picture = e.kind != Kind::Sound;
    let sound = info.sound && e.kind != Kind::Gif && !(e.mute && picture);
    if keep.is_empty() {
        return Err("Nothing is left to save".into());
    }
    if picture && info.width == 0 {
        return Err("This file has no picture. Choose Sound".into());
    }
    if !picture && !sound {
        return Err("This file has no sound".into());
    }

    let mut graph = String::new();
    let mut joined = String::new();
    for i in 0..keep.len() {
        if picture {
            graph += &format!("[{i}:v:0]setpts=PTS-STARTPTS[v{i}];");
            joined += &format!("[v{i}]");
        }
        if sound {
            graph += &format!("[{i}:a:0]asetpts=PTS-STARTPTS[a{i}];");
            joined += &format!("[a{i}]");
        }
    }
    graph += &format!("{joined}concat=n={}:v={}:a={}{}{}", keep.len(), picture as u8, sound as u8,
        if picture { "[v]" } else { "" }, if sound { "[a]" } else { "" });
    let mut rate = None;
    if picture {
        let mut look = vec![];
        match e.shape {
            1 => look.push(r"crop=min(iw\,ih):min(iw\,ih)".to_string()),
            2 => look.push(r"crop=min(iw\,ih*9/16):min(ih\,iw*16/9)".to_string()),
            _ => {}
        }
        if e.kind == Kind::Gif {
            look.push(r"fps=15,scale=min(480\,iw):-2:flags=lanczos,split[p][q];[p]palettegen=stats_mode=diff[c];[q][c]paletteuse=dither=bayer:bayer_scale=4".into());
        } else if e.megabytes > 0 {
            let (bits, height) = budget(e.megabytes, seconds, sound)?;
            rate = Some(bits);
            look.push(format!(r"scale=-2:trunc(min(ih\,{height})/2)*2,format=yuv420p"));
        } else {
            look.push("scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p".into());
        }
        graph += &format!(";[v]{}[o]", look.join(","));
    }

    let partial = output.with_extension(format!("part.{}", extension(e.kind)));
    // x264 cannot read a path with the colon of a Windows drive, so it gets only a name in the temporary folder.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let log = format!("tabrip-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed));
    let (input, partial) = (&std::path::absolute(input).unwrap_or(input.into()), std::path::absolute(&partial).unwrap_or(partial));
    let passes = if rate.is_some() { 2 } else { 1 };
    let mut result = Ok(());
    for pass in 1..=passes {
        let mut c = ffmpeg()?;
        c.current_dir(std::env::temp_dir());
        for (a, b) in &keep {
            c.args(["-ss", &format!("{a:.3}"), "-t", &format!("{:.3}", b - a), "-i"]).arg(input);
        }
        c.args(["-progress", "pipe:1", "-map_chapters", "-1", "-filter_complex"]);
        let first = pass < passes;
        // The first pass looks only at the picture, but each output of the graph must go somewhere.
        c.arg(if first && sound { format!("{graph};[a]anullsink") } else { graph.clone() });
        if picture {
            c.args(["-map", "[o]"]);
        }
        if e.kind == Kind::Video {
            c.args(["-c:v", "libx264", "-preset", if rate.is_some() { "medium" } else { "veryfast" }]);
            match rate {
                Some(bits) => c.args(["-b:v", &bits.to_string(), "-pass:v", &pass.to_string(), "-passlogfile:v"]).arg(&log),
                None => c.args(["-crf", "18"]),
            };
        }
        if sound && !first {
            c.args(["-map", "[a]"]);
            match (e.kind, rate) {
                (Kind::Sound, _) => c.args(["-c:a", "libmp3lame", "-q:a", "0"]),
                (_, Some(_)) => c.args(["-c:a", "aac", "-b:a", "96k"]),
                _ => c.args(["-c:a", "aac", "-b:a", "192k"]),
            };
        }
        if first {
            c.args(["-f", "null", "-"]);
        } else {
            if e.kind == Kind::Video {
                c.args(["-movflags", "+faststart"]);
            }
            c.arg(&partial);
        }
        let part = |p: f32| report((p + (pass - 1) as f32) / passes as f32);
        result = run(c, seconds, &part, cancel);
        if result.is_err() {
            break;
        }
    }
    for end in ["-0.log", "-0.log.mbtree"] {
        let _ = fs::remove_file(std::env::temp_dir().join(format!("{log}{end}")));
    }
    let result = result.and_then(|_| {
        let size = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
        if e.kind == Kind::Video && e.megabytes > 0 && size > e.megabytes as u64 * 1_000_000 {
            return Err(format!("The result was larger than {} MB. Choose a shorter part", e.megabytes));
        }
        fs::rename(&partial, output).map_err(|e| format!("Cannot save the file: {e}"))
    });
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// A name that no other file has: "clip (cut).mp4", then "clip (cut 2).mp4".
pub fn free_name(input: &Path, word: &str, extension: &str) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    let name = |n: String| input.with_file_name(format!("{stem} ({word}{n}).{extension}"));
    let mut path = name(String::new());
    let mut n = 2;
    while path.exists() {
        path = name(format!(" {n}"));
        n += 1;
    }
    path
}

/// Subtitles as plain text. Automatic subtitles repeat each line, so equal lines in a row are kept once.
pub fn transcript(srt: &str) -> String {
    let mut out: Vec<String> = vec![];
    for block in srt.replace('\r', "").split("\n\n") {
        for line in block.lines().skip_while(|l| !l.contains("-->")).skip(1) {
            let mut inside = false;
            let text: String = line.chars().filter(|c| {
                match c { '<' => inside = true, '>' if inside => { inside = false; return false } _ => {} }
                !inside
            }).collect();
            let text = text.trim();
            if !text.is_empty() && !out.iter().rev().take(2).any(|l| l == text) {
                out.push(text.into());
            }
        }
    }
    out.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_right_parts() {
        let e = |start, end, remove| Edit { start, end, remove, ..Default::default() };
        assert_eq!(parts(&e(2.0, 5.0, false), 10.0), [(2.0, 5.0)]);
        assert_eq!(parts(&e(2.0, 0.0, false), 10.0), [(2.0, 10.0)]);
        assert_eq!(parts(&e(2.0, 5.0, true), 10.0), [(0.0, 2.0), (5.0, 10.0)]);
        assert_eq!(parts(&e(0.0, 5.0, true), 10.0), [(5.0, 10.0)]);
        assert!(parts(&e(0.0, 0.0, true), 10.0).is_empty());
    }

    #[test]
    fn makes_a_transcript() {
        let srt = "1\n00:00:00,000 --> 00:00:01,000\nHello <i>there</i>\n\n2\n00:00:01,000 --> 00:00:02,000\nHello there\n2 cats\n";
        assert_eq!(transcript(srt), "Hello there\n2 cats\n");
    }

    #[test]
    fn exports_with_ffmpeg() {
        if tools::ffmpeg().is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("tabrip-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("in put.mp4");
        let made = ffmpeg().unwrap()
            .args(["-f", "lavfi", "-i", "testsrc2=s=641x361:r=30:d=6", "-f", "lavfi", "-i", "sine=d=6", "-pix_fmt", "yuv444p"])
            .arg(&input).status().unwrap();
        assert!(made.success());
        let stop = AtomicBool::new(false);
        let go = |e: Edit| {
            let out = free_name(&input, "cut", extension(e.kind));
            export(&input, &out, &e, &|_| {}, &stop).unwrap();
            let size = fs::metadata(&out).unwrap().len();
            (probe(&out).unwrap(), size)
        };
        let (i, _) = go(Edit { start: 1.0, end: 3.0, ..Default::default() });
        assert!((i.seconds - 2.0).abs() < 0.1 && i.sound && i.width == 640, "{i:?}");
        let (i, _) = go(Edit { start: 1.0, end: 3.0, remove: true, shape: 2, mute: true, ..Default::default() });
        assert!((i.seconds - 4.0).abs() < 0.1 && !i.sound && i.width < i.height, "{i:?}");
        let (i, size) = go(Edit { megabytes: 1, ..Default::default() });
        assert!((i.seconds - 6.0).abs() < 0.1 && size <= 1_000_000, "{i:?} {size}");
        let (i, _) = go(Edit { end: 2.0, kind: Kind::Gif, ..Default::default() });
        assert!((i.seconds - 2.0).abs() < 0.2, "{i:?}");
        let (i, _) = go(Edit { end: 2.0, kind: Kind::Sound, ..Default::default() });
        assert!(i.sound && i.width == 0, "{i:?}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
