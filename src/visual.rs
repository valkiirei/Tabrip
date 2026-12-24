//! Music mode: draws a video with the cover, the title and bars that follow the sound.

use crate::{media, tools};
use std::f32::consts::{PI, TAU};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::{fs, thread};

const FPS: usize = 60;
const RATE: usize = 48000;
const WINDOW: usize = 4096;

pub struct Song<'a> {
    pub sound: &'a Path,
    pub cover: Option<&'a Path>,
    pub title: &'a str,
    pub artist: &'a str,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    /// Bars in a circle around a round cover. If not, a row of bars below the cover.
    pub ring: bool,
    /// 1080x1920 for phones. If not, 1920x1080.
    pub tall: bool,
}

struct Layout {
    w: usize,
    h: usize,
    /// Center and size of the cover.
    cover: (f32, f32, f32, f32),
    radius: f32,
    title_y: usize,
    /// Center line of the row of bars.
    bars_y: f32,
}

impl Layout {
    fn new(style: Style) -> Self {
        let (w, h) = if style.tall { (1080, 1920) } else { (1920, 1080) };
        let (mid, tall) = (w as f32 / 2.0, style.tall);
        match style.ring {
            true => {
                let (y, d) = if tall { (800.0, 520.0) } else { (430.0, 420.0) };
                Layout { w, h, cover: (mid, y, d, d), radius: d / 2.0, title_y: if tall { 1330 } else { 850 }, bars_y: 0.0 }
            }
            false => {
                let (y, cw) = if tall { (680.0, 920.0) } else { (360.0, 880.0) };
                let ch = (cw * 9.0 / 16.0_f32).round();
                Layout { w, h, cover: (mid, y, cw, ch), radius: 28.0, title_y: if tall { 1040 } else { 668 }, bars_y: if tall { 1330.0 } else { 895.0 } }
            }
        }
    }
}

/// `work` is an empty folder for the font and the text. The caller deletes it.
pub fn render(song: &Song, style: Style, work: &Path, output: &Path, report: &dyn Fn(f32), cancel: &AtomicBool) -> Result<(), String> {
    let text = |e: std::io::Error| format!("Cannot make the music video: {e}");
    let info = media::probe(song.sound)?;
    let l = Layout::new(style);
    let scene = Scene::new(song, style, l, work)?;
    let (w, h) = (scene.l.w, scene.l.h);

    let mut decoder = media::ffmpeg()?.arg("-i").arg(song.sound)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", &RATE.to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(text)?;
    let mut sound = std::io::BufReader::with_capacity(1 << 16, decoder.stdout.take().unwrap());

    let partial = output.with_extension("part.mp4");
    let mut encoder = media::ffmpeg()?
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &format!("{w}x{h}"), "-r", &FPS.to_string(), "-i", "-", "-i"])
        .arg(song.sound)
        .args(["-map", "0:v", "-map", "1:a:0", "-c:v", "libx264", "-preset", "veryfast", "-crf", "17", "-pix_fmt", "yuv420p"])
        .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"])
        .args(["-c:a", "aac", "-b:a", "256k", "-movflags", "+faststart"])
        .args(["-metadata", &format!("title={}", song.title), "-metadata", &format!("artist={}", song.artist)])
        .arg(&partial)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(text)?;
    let mut sink = encoder.stdin.take().unwrap();
    let errors = encoder.stderr.take().unwrap();
    let errors = thread::spawn(move || crate::queue::lines(errors).last());

    let frames = (info.seconds * FPS as f64).ceil() as usize;
    let mut ear = Ear::new(if style.ring { 64 } else { 40 });
    ear.hear(&mut sound, WINDOW / 2);
    let threads = thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
    let mut images = vec![vec![0u8; w * h * 3]; threads];
    let mut done = 0;
    let mut result = Ok(());
    'all: while done < frames {
        let count = threads.min(frames - done);
        let moments: Vec<Moment> = (0..count).map(|i| {
            ear.hear(&mut sound, RATE / FPS);
            Moment { bars: ear.levels(), bass: ear.bass, part: (done + i) as f32 / frames as f32 }
        }).collect();
        thread::scope(|s| {
            for (image, m) in images.iter_mut().zip(&moments) {
                let scene = &scene;
                s.spawn(move || scene.draw(m, image));
            }
        });
        for image in &images[..count] {
            // A closed pipe means that ffmpeg stopped. Its own message says why.
            if cancel.load(Relaxed) || sink.write_all(image).is_err() {
                break 'all;
            }
        }
        done += count;
        report(done as f32 / frames as f32);
    }
    drop(sink);
    let _ = decoder.kill();
    let _ = decoder.wait();
    if cancel.load(Relaxed) {
        let _ = encoder.kill();
        result = Err("Stopped".into());
    }
    let ok = encoder.wait().is_ok_and(|s| s.success());
    let error = errors.join().unwrap_or_default();
    if result.is_ok() && !ok {
        result = Err(error.unwrap_or("ffmpeg stopped".into()));
    }
    let result = result.and_then(|_| fs::rename(&partial, output).map_err(text));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

struct Moment {
    bars: Vec<f32>,
    bass: f32,
    part: f32,
}

/// Follows the sound and gives the height of each bar.
struct Ear {
    samples: Vec<f32>,
    levels: Vec<f32>,
    bass: f32,
    /// The loudest recent level, so that quiet songs also move the bars.
    top: f32,
}

impl Ear {
    fn new(bars: usize) -> Self {
        Ear { samples: vec![0.0; WINDOW], levels: vec![0.0; bars], bass: 0.0, top: 0.0 }
    }

    /// Moves the window. After the end of the file, only silence comes in.
    fn hear(&mut self, from: &mut impl Read, count: usize) {
        let mut bytes = vec![0u8; count * 4];
        let mut got = 0;
        while let Ok(n @ 1..) = from.read(&mut bytes[got..]) {
            got += n;
        }
        self.samples.drain(..count);
        self.samples.extend(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    }

    fn levels(&mut self) -> Vec<f32> {
        let mut re: Vec<f32> = self.samples.iter().enumerate()
            .map(|(i, s)| s * (0.5 - 0.5 * (TAU * i as f32 / WINDOW as f32).cos())).collect();
        let mut im = vec![0.0; WINDOW];
        fft(&mut re, &mut im);
        let power = |bin: usize| (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() / (WINDOW as f32 / 4.0);
        let n = self.levels.len();
        let edge = |i: usize| 45.0 * (12000.0_f32 / 45.0).powf(i as f32 / n as f32) * WINDOW as f32 / RATE as f32;
        let mut now: Vec<f32> = (0..n).map(|i| {
            let (a, b) = (edge(i), edge(i + 1));
            // A low bar is narrower than one step of the analysis, so mix the two steps next to it.
            let mid = (a + b) / 2.0;
            let mix = power(mid as usize) * (1.0 - mid.fract()) + power(mid as usize + 1) * mid.fract();
            let peak = (a.ceil() as usize..=b as usize).map(power).fold(mix, f32::max);
            // High tones have less energy, so lift them.
            let db = 20.0 * peak.max(1e-6).log10() + 16.0 * i as f32 / n as f32;
            db
        }).collect();
        let loud = now.iter().copied().fold(-60.0, f32::max);
        self.top = if self.top == 0.0 { loud.max(-40.0) } else { (self.top - 0.02).max(loud).max(-45.0) };
        for v in &mut now {
            *v = ((*v - self.top + 42.0) / 42.0).clamp(0.0, 1.0).powf(1.7);
        }
        for i in 0..n {
            let (a, b) = (now[i.saturating_sub(1)], now[(i + 1).min(n - 1)]);
            let target = now[i] * 0.6 + (a + b) * 0.2;
            let speed = if target > self.levels[i] { 0.45 } else { 0.11 };
            self.levels[i] += (target - self.levels[i]) * speed;
        }
        let bass = now[..n / 6].iter().sum::<f32>() / (n / 6) as f32;
        self.bass += (bass - self.bass) * if bass > self.bass { 0.35 } else { 0.07 };
        self.levels.clone()
    }
}

pub fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        for k in 0..len / 2 {
            let (s, c) = (-TAU * k as f32 / len as f32).sin_cos();
            for a in (k..n).step_by(len) {
                let b = a + len / 2;
                let (x, y) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                re[a] += x;
                im[a] += y;
            }
        }
        len *= 2;
    }
}

struct Scene {
    l: Layout,
    style: Style,
    /// Everything that does not move.
    still: Vec<u8>,
    /// The light around the cover, for the area `glow_box` (x, y, width, height).
    glow: Vec<f32>,
    glow_box: (usize, usize, usize, usize),
    color: [f32; 3],
}

impl Scene {
    fn new(song: &Song, style: Style, l: Layout, work: &Path) -> Result<Self, String> {
        let (w, h) = (l.w, l.h);
        let (cx, cy, cw, ch) = l.cover;
        let picture = |vf: String, size: usize| -> Option<Vec<u8>> {
            let out = media::ffmpeg().ok()?.arg("-i").arg(song.cover?)
                .args(["-vf", &vf, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).output().ok()?;
            (out.stdout.len() == size).then_some(out.stdout)
        };
        let fill = |w: usize, h: usize| format!("scale={w}:{h}:force_original_aspect_ratio=increase:flags=lanczos,crop={w}:{h}");
        let (cwi, chi) = (cw as usize, ch as usize);
        let cover = picture(fill(cwi, chi), cwi * chi * 3).unwrap_or_else(|| vec![38; cwi * chi * 3]);
        let soft = picture(format!("{},gblur=sigma=5,scale={w}:{h}:flags=bicubic,gblur=sigma=24", fill(w / 20, h / 20)), w * h * 3)
            .unwrap_or_else(|| vec![60; w * h * 3]);
        let color = accent(&cover);
        let words = text_mask(song, &l, work)?;

        let mut still = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let (dx, dy) = ((px / w as f32 - 0.5) * 2.0, (py / h as f32 - 0.5) * 2.0);
                let dim = 0.36 * (1.0 - 0.45 * ((dx * dx + dy * dy) / 2.0));
                // A soft shadow below the cover lifts it from the background.
                let shadow = 1.0 - 0.55 * (1.0 - rounded(px - cx, py - cy - 18.0, cw, ch, l.radius).max(0.0) / 60.0).clamp(0.0, 1.0).powi(2);
                let inside = coverage(rounded(px - cx, py - cy, cw, ch, l.radius));
                let (u, v) = ((px - cx + cw / 2.0) as usize, (py - cy + ch / 2.0) as usize);
                let noise = ((x * 7919 + y * 104729) % 101) as f32 / 101.0 - 0.5;
                for c in 0..3 {
                    let mut p = soft[i * 3 + c] as f32 * dim * shadow + noise + 3.0;
                    if inside > 0.0 {
                        let picture = cover[(v.min(chi - 1) * cwi + u.min(cwi - 1)) * 3 + c] as f32;
                        p += (picture - p) * inside;
                    }
                    p += (250.0 - p) * words[i] as f32 / 255.0;
                    still[i * 3 + c] = p.clamp(0.0, 255.0) as u8;
                }
            }
        }

        let reach = 170.0;
        let (gx, gy) = ((cx - cw / 2.0 - reach).max(0.0) as usize, (cy - ch / 2.0 - reach).max(0.0) as usize);
        let gw = ((cx + cw / 2.0 + reach) as usize).min(w) - gx;
        let gh = ((cy + ch / 2.0 + reach) as usize).min(h) - gy;
        let mut glow = vec![0.0; gw * gh];
        for y in 0..gh {
            for x in 0..gw {
                let d = rounded((gx + x) as f32 + 0.5 - cx, (gy + y) as f32 + 0.5 - cy, cw, ch, l.radius);
                let out = 1.0 - coverage(d);
                glow[y * gw + x] = out * (1.0 - d.max(0.0) / reach).max(0.0).powi(3);
            }
        }
        Ok(Scene { l, style, still, glow, glow_box: (gx, gy, gw, gh), color })
    }

    fn draw(&self, m: &Moment, image: &mut [u8]) {
        image.copy_from_slice(&self.still);
        let (gx, gy, gw, gh) = self.glow_box;
        let light = 0.15 + 0.75 * m.bass;
        for y in 0..gh {
            let row = ((gy + y) * self.l.w + gx) * 3;
            for (x, g) in self.glow[y * gw..(y + 1) * gw].iter().enumerate() {
                if *g > 0.004 {
                    for c in 0..3 {
                        let p = &mut image[row + x * 3 + c];
                        *p = (*p as f32 + g * light * self.color[c] * 0.55).min(255.0) as u8;
                    }
                }
            }
        }
        let n = m.bars.len();
        if self.style.ring {
            let (cx, cy, d, _) = self.l.cover;
            let inner = d / 2.0 + 26.0 + 10.0 * m.bass;
            let longest = if self.style.tall { 190.0 } else { 150.0 };
            for (i, v) in m.bars.iter().enumerate() {
                let a = PI * (i as f32 + 0.5) / n as f32;
                for side in [-1.0, 1.0] {
                    // The low tones are at the bottom, and the two halves mirror each other.
                    let (s, c) = (side * a.sin(), a.cos());
                    let far = inner + 3.0 + v * longest;
                    self.capsule(image, (cx + s * inner, cy + c * inner), (cx + s * far, cy + c * far), 4.0, i as f32 / n as f32, *v);
                }
            }
        } else {
            let (mid, y) = (self.l.w as f32 / 2.0, self.l.bars_y);
            let step = if self.style.tall { 11.8 } else { 18.0 };
            for (i, v) in m.bars.iter().enumerate() {
                for side in [-1.0, 1.0] {
                    let x = mid + side * (i as f32 + 0.5) * step;
                    let half = 1.0 + v * 88.0;
                    self.capsule(image, (x, y - half), (x, y + half), step * 0.27, i as f32 / n as f32, *v);
                }
            }
        }
        // A thin line shows the position in the song.
        let (mid, y, half) = (self.l.w as f32 / 2.0, self.l.h as f32 - 54.0, self.l.w as f32 * 0.19);
        self.line(image, (mid - half, y), (mid + half, y), 2.0, [255.0; 3], 0.16);
        self.line(image, (mid - half, y), (mid - half + 2.0 * half * m.part, y), 2.0, [255.0; 3], 0.85);
    }

    /// Louder bars and bars near the middle are closer to white.
    fn capsule(&self, image: &mut [u8], a: (f32, f32), b: (f32, f32), r: f32, place: f32, level: f32) {
        let white = (0.25 + 0.55 * level) * (1.0 - 0.6 * place);
        let color = self.color.map(|c| c + (255.0 - c) * white);
        self.line(image, a, b, r, color, 0.55 + 0.45 * level.sqrt());
    }

    fn line(&self, image: &mut [u8], a: (f32, f32), b: (f32, f32), r: f32, color: [f32; 3], alpha: f32) {
        let (w, h) = (self.l.w, self.l.h);
        let low = |p: f32, q: f32| (p.min(q) - r - 1.0).max(0.0) as usize;
        let high = |p: f32, q: f32, end: usize| ((p.max(q) + r + 2.0).max(0.0) as usize).min(end);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = (dx * dx + dy * dy).max(1e-6);
        for y in low(a.1, b.1)..high(a.1, b.1, h) {
            for x in low(a.0, b.0)..high(a.0, b.0, w) {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((px * dx + py * dy) / length).clamp(0.0, 1.0);
                let d = ((px - t * dx).powi(2) + (py - t * dy).powi(2)).sqrt() - r;
                let cover = coverage(d) * alpha;
                if cover > 0.0 {
                    for c in 0..3 {
                        let p = &mut image[(y * w + x) * 3 + c];
                        *p = (*p as f32 + (color[c] - *p as f32) * cover) as u8;
                    }
                }
            }
        }
    }
}

/// The distance to the edge of a box with round corners. Negative is inside.
fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (qx, qy) = (x.abs() - w / 2.0 + r, y.abs() - h / 2.0 + r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

fn coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// The strongest color of the cover, made light enough for a dark background.
fn accent(rgb: &[u8]) -> [f32; 3] {
    let mut bins = [[0.0f32; 4]; 24];
    for p in rgb.chunks_exact(3).step_by(7) {
        let [r, g, b] = [p[0], p[1], p[2]].map(|v| v as f32 / 255.0);
        let (top, low) = (r.max(g).max(b), r.min(g).min(b));
        let range = top - low;
        if range < 0.12 || top < 0.2 {
            continue;
        }
        let hue = if top == r { (g - b) / range } else if top == g { 2.0 + (b - r) / range } else { 4.0 + (r - g) / range };
        let bin = &mut bins[(hue.rem_euclid(6.0) * 4.0) as usize % 24];
        let weight = range * top;
        for (sum, v) in bin.iter_mut().zip([r, g, b, 1.0]) {
            *sum += v * weight;
        }
    }
    let best = bins.iter().max_by(|a, b| a[3].total_cmp(&b[3])).unwrap();
    // Less than about 1% color is a black and white cover.
    if best[3] < rgb.len() as f32 / 21.0 * 0.006 {
        return [232.0, 236.0, 244.0];
    }
    let color = [best[0], best[1], best[2]].map(|v| v / best[3]);
    let top = color.iter().copied().fold(0.0, f32::max);
    // Full brightness, with some white mixed in.
    color.map(|v| (v / top * 0.78 + 0.22) * 255.0)
}

/// The title and the artist as one gray image. ffmpeg draws the letters.
fn text_mask(song: &Song, l: &Layout, work: &Path) -> Result<Vec<u8>, String> {
    let text = |e: std::io::Error| format!("Cannot make the music video: {e}");
    fs::create_dir_all(work).map_err(text)?;
    fs::write(work.join("bold.otf"), include_bytes!("../ui/fonts/Inter-SemiBold.otf")).map_err(text)?;
    fs::write(work.join("plain.otf"), include_bytes!("../ui/fonts/Inter-Regular.otf")).map_err(text)?;
    let room = if l.w < 1200 { 34 } else { 58 };
    let title = shorten(song.title, room);
    let artist = shorten(song.artist, room + 12);
    fs::write(work.join("title.txt"), &title).map_err(text)?;
    fs::write(work.join("artist.txt"), &artist).map_err(text)?;
    let font = |ours: &str, words: &str| other_font(words).unwrap_or(ours.to_string());
    let line = |file: &str, font: String, size: u32, y: usize, color: &str|
        format!("drawtext=textfile={file}:expansion=none:fontfile={font}:fontsize={size}:fontcolor={color}:x=(w-text_w)/2:y={y}");
    let filter = format!("{},{}",
        line("title.txt", font("bold.otf", &title), 46, l.title_y, "white"),
        line("artist.txt", font("plain.otf", &artist), 30, l.title_y + 68, "0xa8a8a8"));
    let out = media::ffmpeg()?.current_dir(work)
        .args(["-f", "lavfi", "-i", &format!("color=black:s={}x{}", l.w, l.h), "-vf", &filter])
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).output().map_err(text)?;
    if out.stdout.len() != l.w * l.h * 3 {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Cannot draw the title: {}", why.lines().last().unwrap_or("unknown error")));
    }
    Ok(out.stdout.chunks_exact(3).map(|p| p[0]).collect())
}

fn shorten(text: &str, room: usize) -> String {
    // The font has no emoji.
    let text: String = text.chars().filter(|c| !c.is_control() && !matches!(*c as u32, 0x2600..=0x27bf | 0xfe0f | 0x200d | 0x1f000..)).collect();
    // Chinese, Japanese and Korean letters use the space of two.
    let wide = |c: char| if (c as u32) >= 0x1100 { 2 } else { 1 };
    if text.chars().map(wide).sum::<usize>() <= room {
        return text.trim().into();
    }
    let mut used = 0;
    let cut: String = text.chars().take_while(|c| { used += wide(*c); used < room }).collect();
    format!("{}…", cut.trim())
}

/// Our font has Latin, Greek and Cyrillic letters. Use a font from Windows for the others.
fn other_font(text: &str) -> Option<String> {
    let has = |a: u32, b: u32| text.chars().any(|c| (a..=b).contains(&(c as u32)));
    let name = if has(0xac00, 0xd7a3) || has(0x1100, 0x11ff) { "malgun.ttf" }
        else if has(0x2e80, 0x9fff) || has(0xf900, 0xfaff) || has(0xff00, 0xffef) { "msyh.ttc" }
        else if has(0x0590, 0x1cff) { "segoeui.ttf" }
        else { return None };
    let path = tools::windows_dir().join("Fonts").join(name);
    // In a filter, the colon after the drive letter needs a backslash for each of two readers.
    path.is_file().then(|| path.to_string_lossy().replace('\\', "/").replace(':', r"\\:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_tone() {
        let mut re: Vec<f32> = (0..1024).map(|i| (TAU * 37.0 * i as f32 / 1024.0).sin()).collect();
        let mut im = vec![0.0; 1024];
        fft(&mut re, &mut im);
        let best = (0..512).max_by(|a, b| (re[*a].hypot(im[*a])).total_cmp(&re[*b].hypot(im[*b]))).unwrap();
        assert_eq!(best, 37);
    }

    #[test]
    fn shortens_long_titles() {
        assert_eq!(shorten("Short 🎵", 10), "Short");
        assert_eq!(shorten("a long title here", 8), "a long…");
    }

    /// For a look at the result: SONG=a.m4a COVER=a.jpg OUT=dir cargo test --release looks -- --ignored
    #[test]
    #[ignore]
    fn looks() {
        let var = |n| std::path::PathBuf::from(std::env::var(n).unwrap());
        let (sound, cover, out) = (var("SONG"), var("COVER"), var("OUT"));
        let song = Song { sound: &sound, cover: Some(&cover), title: "Midnight Drive: a long night (Official Video)", artist: "The Sample Band" };
        for (name, ring, tall) in [("bars", false, false), ("ring", true, false), ("tall", false, true), ("tallring", true, true)] {
            let start = std::time::Instant::now();
            render(&song, Style { ring, tall }, &out.join("work"), &out.join(format!("{name}.mp4")), &|_| {}, &AtomicBool::new(false)).unwrap();
            println!("{name}: {:?}", start.elapsed());
        }
    }
}
