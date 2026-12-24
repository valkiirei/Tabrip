//! Pictures and playback for the editor. The exports are in `media`.

use crate::{desktop, media};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fs, thread};

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

const FPS: u32 = 24;
const STRIP: usize = 12;
const STRIP_SIZE: (usize, usize) = (96, 58);

/// The size of a picture that fits in the preview.
fn fit(info: &media::Info) -> (u32, u32) {
    let scale = (640.0 / info.width as f64).min(360.0 / info.height as f64).min(1.0);
    let even = |v: u32| ((v as f64 * scale / 2.0).round() as u32 * 2).max(2);
    (even(info.width), even(info.height))
}

fn frame(file: &Path, headers: &str, at: f64, filter: &str, (w, h): (u32, u32)) -> Option<Vec<u8>> {
    let mut c = media::ffmpeg().ok()?;
    media::headers(&mut c, headers);
    let out = c.args(["-ss", &format!("{at:.3}"), "-i"]).arg(file)
        .args(["-map", "0:v:0", "-vf", filter, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).output().ok()?;
    (out.stdout.len() == (w * h * 3) as usize).then_some(out.stdout)
}

pub enum Show {
    Frame(Pixels),
    Strip(Pixels),
    /// The position of the playback, or None at its end.
    Playhead(Option<f64>),
}

pub struct Editor {
    pub file: PathBuf,
    /// The same as `file`, but a site can keep the picture and the sound apart.
    sound: PathBuf,
    headers: String,
    pub info: media::Info,
    seek: Sender<f64>,
    show: Arc<dyn Fn(Show) + Send + Sync>,
    /// Changes at each start and stop of the playback.
    playing: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
}

impl Editor {
    pub fn open(file: PathBuf, info: media::Info, show: impl Fn(Show) + Send + Sync + 'static) -> Self {
        Self::remote(file.clone(), file, String::new(), info, show)
    }

    /// `file` and `sound` can also be addresses, because ffmpeg reads both.
    pub fn remote(file: PathBuf, sound: PathBuf, headers: String, info: media::Info, show: impl Fn(Show) + Send + Sync + 'static) -> Self {
        let (seek, times) = channel::<f64>();
        let show: Arc<dyn Fn(Show) + Send + Sync> = Arc::new(show);
        let closed = Arc::new(AtomicBool::new(false));
        if info.width > 0 {
            let (size, path, head, send) = (fit(&info), file.clone(), headers.clone(), show.clone());
            thread::spawn(move || {
                while let Ok(mut at) = times.recv() {
                    // Only the newest position is of interest.
                    while let Ok(newer) = times.try_recv() {
                        at = newer;
                    }
                    // There is no picture exactly at the end.
                    let at = at.min(info.seconds - 0.1).max(0.0);
                    if let Some(p) = frame(&path, &head, at, &format!("scale={}:{}", size.0, size.1), size) {
                        send(Show::Frame(Pixels::clone_from_slice(&p, size.0, size.1)));
                    }
                }
            });
            let (path, head, send, closed) = (file.clone(), headers.clone(), show.clone(), closed.clone());
            thread::spawn(move || strip(&path, &head, info.seconds, &send, &closed));
            let _ = seek.send(0.0);
        }
        Editor { file, sound, headers, info, seek, show, playing: Default::default(), closed, cancel: Default::default() }
    }

    pub fn seek(&self, at: f64) {
        self.stop();
        let _ = self.seek.send(at);
    }

    pub fn stop(&self) {
        self.playing.fetch_add(1, Relaxed);
        desktop::play(None);
        (self.show)(Show::Playhead(None));
    }

    pub fn play(&self, start: f64, end: f64) {
        self.stop();
        let run = self.playing.load(Relaxed);
        let (file, track, headers, info, show, playing) = (self.file.clone(), self.sound.clone(), self.headers.clone(), self.info, self.show.clone(), self.playing.clone());
        // ponytail: plays 2 minutes at most, because the sound goes through a WAV file first.
        let length = (end - start).clamp(0.0, 120.0);
        thread::spawn(move || {
            let current = || playing.load(Relaxed) == run;
            let wav = std::env::temp_dir().join(format!("tabrip-{}-{run}.wav", std::process::id()));
            let part = |c: &mut std::process::Command, from: &Path| {
                media::headers(c, &headers);
                c.args(["-ss", &format!("{start:.3}"), "-t", &format!("{length:.3}"), "-i"]).arg(from);
            };
            let sound = info.sound && media::ffmpeg().is_ok_and(|mut c| {
                part(&mut c, &track);
                c.args(["-vn", "-ac", "2", "-ar", "44100"]).arg(&wav).status().is_ok_and(|s| s.success())
            });
            let mut pictures = (info.width > 0).then(|| {
                let (w, h) = fit(&info);
                let mut c = media::ffmpeg().ok()?;
                part(&mut c, &file);
                c.args(["-map", "0:v:0", "-vf", &format!("fps={FPS},scale={w}:{h}"), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
                c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()
            }).flatten();
            let (w, h) = if info.width > 0 { fit(&info) } else { (0, 0) };
            let mut picture = vec![0; (w * h * 3) as usize];
            let mut next = |p: &mut Vec<u8>| pictures.as_mut().is_some_and(|c| c.stdout.as_mut().unwrap().read_exact(p).is_ok());
            let mut ready = next(&mut picture);
            if current() {
                if sound {
                    desktop::play(Some(&wav));
                }
                let clock = Instant::now();
                for i in 0.. {
                    let at = i as f64 / FPS as f64;
                    if at >= length || !current() {
                        break;
                    }
                    if let Some(wait) = Duration::from_secs_f64(at).checked_sub(clock.elapsed()) {
                        thread::sleep(wait);
                    }
                    if !current() {
                        break;
                    }
                    if ready {
                        show(Show::Frame(Pixels::clone_from_slice(&picture, w, h)));
                    }
                    show(Show::Playhead(Some(start + at)));
                    ready = next(&mut picture);
                }
                if current() {
                    show(Show::Playhead(None));
                    desktop::play(None);
                }
            }
            if let Some(mut c) = pictures {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = fs::remove_file(&wav);
        });
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.stop();
        self.closed.store(true, Relaxed);
        self.cancel.store(true, Relaxed);
    }
}

/// Small pictures for the time bar. They appear one after the other.
fn strip(file: &Path, headers: &str, seconds: f64, show: &Arc<dyn Fn(Show) + Send + Sync>, closed: &AtomicBool) {
    let (w, h) = STRIP_SIZE;
    let mut all = vec![24u8; w * STRIP * h * 3];
    let filter = format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}");
    for i in 0..STRIP {
        if closed.load(Relaxed) {
            return;
        }
        let at = seconds * (i as f64 + 0.5) / STRIP as f64;
        let Some(p) = frame(file, headers, at, &filter, (w as u32, h as u32)) else { continue };
        for y in 0..h {
            let to = (y * w * STRIP + i * w) * 3;
            all[to..to + w * 3].copy_from_slice(&p[y * w * 3..(y + 1) * w * 3]);
        }
        show(Show::Strip(Pixels::clone_from_slice(&all, (w * STRIP) as u32, h as u32)));
    }
}

/// "1:05.5", "65.5" or "1:02:03" as seconds.
pub fn read_time(text: &str) -> Option<f32> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for p in parts {
        let v: f32 = p.trim().replace(',', ".").parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

pub fn show_time(seconds: f32) -> String {
    let tenths = (seconds.max(0.0) as f64 * 10.0).round() as u64;
    let text = crate::queue::clock(tenths / 10);
    if tenths % 10 == 0 { text } else { format!("{text}.{}", tenths % 10) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_go_both_ways() {
        for (text, seconds) in [("1:05.5", 65.5), ("0:07", 7.0), ("1:02:03", 3723.0)] {
            assert_eq!(read_time(text), Some(seconds));
            assert_eq!(show_time(seconds), text);
        }
        assert_eq!((read_time("7,5"), read_time("x"), read_time("-1"), read_time("1:1:1:1")), (Some(7.5), None, None, None));
    }
}
