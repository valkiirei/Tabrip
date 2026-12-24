//! Finds the name of the music at one moment of a video.
//!
//! The fingerprint method comes from SongRec by marin-m (https://github.com/marin-m/SongRec, GPL-3.0-or-later).
//! Shazam has no official service for this, so it can stop at any time. Only the fingerprint goes to Shazam, not the sound.

use crate::{media, queue, tools, visual};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Child, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::thread;

/// The length of sound that one search uses.
pub const PART: f64 = 12.0;
const RATE: usize = 16000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub link: String,
}

/// A video that is not downloaded. ffmpeg reads the parts that it needs from these addresses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub title: String,
    pub info: media::Info,
    pub picture: String,
    pub sound: String,
    pub headers: String,
    /// YouTube refuses an address that is used before this time, in seconds since 1970.
    pub ready: u64,
    /// The song that the site itself names.
    pub listed: Option<Song>,
}

const FIELDS: &str = "@S%(.{title,duration,is_live,width,height,url,http_headers,requested_formats,available_at,track,artist,artists,album})j";

/// Starts yt-dlp to get the addresses. The caller keeps the process, to stop it when they are not needed.
pub fn open(url: &str, s: &crate::Settings, end: impl FnOnce(Result<Source, String>) + Send + 'static) -> Result<Child, String> {
    let program = tools::yt_dlp().ok_or("yt-dlp is not installed")?;
    let mut child = tools::command(program)
        .args(["--ignore-config", "--no-playlist", "--playlist-items", "1", "--encoding", "utf-8", "--color", "never"])
        .args(queue::source(s))
        // A small picture is enough, and it is fast.
        .args(["-f", "b[height<=480][height>=200]/bv*[height<=480]+ba/b/ba", "--print", FIELDS, "--", url])
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    thread::spawn(move || {
        let error = thread::spawn(move || queue::lines(err).filter(|l| l.starts_with("ERROR:")).last().map(|l| queue::reason(&l)));
        let found = queue::lines(out).find_map(|l| Some(parse_source(&serde_json::from_str(l.strip_prefix("@S")?).ok()?)));
        let found = found.map(|f| f.map(|mut s| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            thread::sleep(Duration::from_secs((s.ready + 1).saturating_sub(now).min(20)));
            // Not all sites tell the size of the picture.
            if s.info.width == 0 && !s.picture.is_empty() {
                if let Ok(i) = media::probe(s.picture.as_ref()) {
                    (s.info.width, s.info.height) = (i.width, i.height);
                }
            }
            s
        }));
        end(found.unwrap_or_else(|| Err(error.join().ok().flatten().unwrap_or("No details found".into()))));
    });
    Ok(child)
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().trim().to_string()
}

fn parse_source(v: &Value) -> Result<Source, String> {
    let seconds = v["duration"].as_f64().unwrap_or(0.0);
    if v["is_live"] == true || seconds <= 0.0 {
        return Err("This does not work with live videos".into());
    }
    let parts = v["requested_formats"].as_array().filter(|p| !p.is_empty());
    let ready = parts.into_iter().flatten().chain([v]).filter_map(|p| p["available_at"].as_u64()).max().unwrap_or(0);
    let (picture, sound) = parts.map_or((v, v), |p| (&p[0], &p[p.len() - 1]));
    let address = |v: &Value| Some(text(&v["url"])).filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    let sound_url = address(sound).ok_or("This video has no sound that the app can read")?;
    // A line break in a value would add a header of its own.
    let headers = sound["http_headers"].as_object().map(|h| h.iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?)))
        .filter(|(k, v)| !format!("{k}{v}").contains(['\r', '\n']))
        .map(|(k, v)| format!("{k}: {v}\r\n")).collect()).unwrap_or_default();
    let size = |key: &str| [&picture[key], &v[key]].iter().find_map(|v| v.as_u64()).unwrap_or(0) as u32;
    let (width, height) = (size("width"), size("height"));
    let track = text(&v["track"]);
    let artist = v["artists"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).filter(|a| !a.is_empty());
    Ok(Source {
        title: text(&v["title"]),
        info: media::Info { seconds, width: if height > 0 { width } else { 0 }, height, sound: true, ..Default::default() },
        picture: address(picture).unwrap_or_default(),
        sound: sound_url,
        headers,
        ready,
        listed: (!track.is_empty()).then(|| Song { title: track, artist: artist.unwrap_or(text(&v["artist"])), album: text(&v["album"]), link: String::new() }),
    })
}

/// None means that Shazam does not know the sound at this moment.
pub fn find(source: &Source, at: f64) -> Result<Option<Song>, String> {
    let sound = listen(source, at).or_else(|e| {
        // A site can refuse one time and then accept.
        if !e.contains("403") {
            return Err(e);
        }
        thread::sleep(Duration::from_secs(3));
        listen(source, at)
    })?;
    if sound.iter().all(|s| s.unsigned_abs() < 40) { Ok(None) } else { ask(&sound) }
}

fn listen(source: &Source, at: f64) -> Result<Vec<i16>, String> {
    let mut c = media::ffmpeg()?;
    media::headers(&mut c, &source.headers);
    let mut child = c.args(["-ss", &format!("{at:.3}"), "-t", &PART.to_string(), "-i", &source.sound])
        .args(["-map", "0:a:0", "-ac", "1", "-ar", &RATE.to_string(), "-f", "s16le", "-"])
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Cannot start ffmpeg: {e}"))?;
    let mut sound = child.stdout.take().unwrap();
    let error = child.stderr.take().unwrap();
    let error = thread::spawn(move || queue::lines(error).last());
    let read = thread::spawn(move || {
        let mut all = vec![];
        let _ = std::io::Read::read_to_end(&mut sound, &mut all);
        all
    });
    // A site that stops answering must not hold the search forever.
    let mut left = 400;
    while !read.is_finished() && left > 0 {
        thread::sleep(Duration::from_millis(100));
        left -= 1;
    }
    let _ = child.kill();
    let _ = child.wait();
    let bytes = read.join().unwrap_or_default();
    let samples: Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    if samples.len() < RATE * 3 {
        return Err(error.join().ok().flatten().unwrap_or("Could not read the sound of this video".into()));
    }
    Ok(samples)
}

fn ask(samples: &[i16]) -> Result<Option<Song>, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u32;
    let body = json!({
        "signature": { "samplems": samples.len() * 1000 / RATE, "timestamp": now, "uri": format!("data:audio/vnd.shazam.sig;base64,{}", base64(&fingerprint(samples))) },
        "timestamp": now,
        "timezone": "Europe/London"
    }).to_string();
    let url = format!("https://amp.shazam.com/discovery/v5/en/US/android/-/tag/{}/{}?sync=true&webv3=true&sampling=true&connected=&shazamapiversion=v3&sharehub=true&video=v3", uuid().to_uppercase(), uuid());
    let mut c = tools::curl()
        .args(["-sS", "--max-time", "20", "--proto", "=https", "-A", concat!("tabrip/", env!("CARGO_PKG_VERSION")), "-H", "Content-Type: application/json", "-H", "Content-Language: en_US"])
        .args(["--data-binary", "@-", "-w", "\n%{http_code}", &url])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("Cannot start curl: {e}"))?;
    let _ = c.stdin.take().unwrap().write_all(body.as_bytes());
    let out = c.wait_with_output().map_err(|e| e.to_string())?;
    let out = String::from_utf8_lossy(&out.stdout);
    let (answer, code) = out.rsplit_once('\n').unwrap_or_default();
    match code {
        "200" => serde_json::from_str(answer).map(|v| parse_song(&v)).map_err(|_| "Shazam gave an answer that the app does not know".into()),
        "429" => Err("Too many searches. Wait some minutes, then try again".into()),
        "000" | "" => Err("No connection to Shazam. Check your internet, then try again".into()),
        code => Err(format!("Shazam did not accept the search, code {code}")),
    }
}

fn parse_song(v: &Value) -> Option<Song> {
    let t = &v["track"];
    let title = text(&t["title"]);
    let album = t["sections"].as_array().into_iter().flatten()
        .flat_map(|s| s["metadata"].as_array().into_iter().flatten())
        .find(|m| m["title"] == "Album").map(|m| text(&m["text"])).unwrap_or_default();
    let link = [&t["url"], &t["share"]["href"]].iter().map(|l| text(l)).find(|l| l.starts_with("https://www.shazam.com/")).unwrap_or_default();
    (!title.is_empty()).then(|| Song { title, artist: text(&t["subtitle"]), album, link })
}

/// A new random id. The standard library makes random keys for its hash maps.
fn uuid() -> String {
    use std::hash::{BuildHasher, RandomState};
    let r = || RandomState::new().hash_one(0);
    let (a, b) = (r(), r());
    format!("{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}", a >> 32, a >> 16 & 0xffff, a & 0xfff, b >> 48 & 0x3fff | 0x8000, b & 0xffff_ffff_ffff)
}

struct Peak {
    pass: u32,
    size: u16,
    bin: u16,
}

/// The strong tones in four bands: 250 to 520 Hz, to 1450 Hz, to 3500 Hz and to 5500 Hz.
fn peaks(samples: &[i16]) -> [Vec<Peak>; 4] {
    let mut bands: [Vec<Peak>; 4] = Default::default();
    let window: Vec<f32> = (1..=2048).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 2049.0).cos()).collect();
    let mut last = vec![0i16; 2048];
    let mut lines = vec![vec![0.0f32; 1025]; 256];
    let mut spread = lines.clone();
    for (pass, chunk) in samples.chunks_exact(128).enumerate() {
        last.drain(..128);
        last.extend_from_slice(chunk);
        let mut re: Vec<f32> = last.iter().zip(&window).map(|(s, w)| *s as f32 * w).collect();
        let mut im = vec![0.0; 2048];
        visual::fft(&mut re, &mut im);
        let line: Vec<f32> = (0..=1024).map(|i| ((re[i] * re[i] + im[i] * im[i]) / (1 << 17) as f32).max(1e-10)).collect();
        let mut wide = line.clone();
        for i in 0..=1022 {
            wide[i] = line[i].max(line[i + 1]).max(line[i + 2]);
        }
        for back in [1, 3, 6] {
            let old = &mut spread[(pass + 256 - back) & 255];
            old.iter_mut().zip(&wide).for_each(|(o, w)| *o = o.max(*w));
        }
        lines[pass & 255] = line;
        spread[pass & 255] = wide;
        // `at` is the place that comes after the newest line.
        let at = pass + 1;
        if at < 46 {
            continue;
        }
        let place = |offset: i32| (at as i32 + 256 + offset) as usize & 255;
        let (now, near) = (&lines[place(-46)], &spread[place(-49)]);
        for i in 10..=1014usize {
            if now[i] < 1.0 / 64.0 || now[i] < near[i - 1] {
                continue;
            }
            let beside = [-10, -7, -4, -3, 1, 2, 5, 8].iter().any(|o| near[(i as i32 + o) as usize] >= now[i]);
            if beside || [-53, -45, 165, 172, 179, 186, 193, 200, 214, 221, 228, 235, 242, 249].iter().any(|o| spread[place(*o)][i - 1] >= now[i]) {
                continue;
            }
            let size = |i: usize| now[i].ln().max(1.0 / 64.0) * 1477.3 + 6144.0;
            let (before, top, after) = (size(i - 1), size(i), size(i + 1));
            let shift = (after - before) * 32.0 / (top * 2.0 - before - after);
            let bin = (i as i32 * 64 + shift as i32) as u16;
            let band = match (bin as f32 * (RATE as f32 / 2.0 / 1024.0 / 64.0)) as i32 {
                250..=519 => 0,
                520..=1449 => 1,
                1450..=3499 => 2,
                3500..=5500 => 3,
                _ => continue,
            };
            bands[band].push(Peak { pass: (at - 46) as u32, size: top as u16, bin });
        }
    }
    bands
}

/// The message format of Shazam.
fn fingerprint(samples: &[i16]) -> Vec<u8> {
    let mut body = vec![];
    for (band, peaks) in peaks(samples).iter().enumerate().filter(|(_, p)| !p.is_empty()) {
        let (mut data, mut pass) = (vec![], 0);
        for p in peaks {
            if p.pass - pass >= 255 {
                data.push(0xff);
                data.extend(p.pass.to_le_bytes());
                pass = p.pass;
            }
            data.push((p.pass - pass) as u8);
            data.extend(p.size.to_le_bytes());
            data.extend(p.bin.to_le_bytes());
            pass = p.pass;
        }
        body.extend((0x6003_0040 + band as u32).to_le_bytes());
        body.extend((data.len() as u32).to_le_bytes());
        data.resize(data.len().next_multiple_of(4), 0);
        body.extend(data);
    }
    let size = body.len() as u32 + 8;
    let length = samples.len() as u32 + (RATE as f32 * 0.24) as u32;
    let mut all: Vec<u8> = [size, 0x9411_9c00, 0, 0, 0, 3 << 27, 0, 0, length, (15 << 19) + 0x40000, 0x4000_0000, size].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    all.extend(body);
    let mut out = 0xcafe_2580u32.to_le_bytes().to_vec();
    out.extend(crc32(&all).to_le_bytes());
    out.extend(all);
    out
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, b| (0..8).fold(c ^ *b as u32, |c, _| c >> 1 ^ 0xedb8_8320 * (c & 1)))
}

fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    data.chunks(3).flat_map(|c| {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        (0..4).map(move |i| if i > c.len() { '=' } else { LETTERS[(v >> (18 - 6 * i) & 63) as usize] as char })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_message() {
        assert_eq!((base64(b"a"), base64(b"ab"), base64(b"abc")), ("YQ==".into(), "YWI=".into(), "YWJj".into()));
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        // Two tones that start and stop give peaks near 1000 and 3000 Hz.
        let samples: Vec<i16> = (0..RATE * 6).map(|i| {
            let t = i as f32 / RATE as f32;
            if t.fract() < 0.3 { ((t * 1000.0 * 6.2832).sin() * 9000.0 + (t * 3000.0 * 6.2832).sin() * 6000.0) as i16 } else { 0 }
        }).collect();
        let near = |band: usize, hz: f32| peaks(&samples)[band].iter().any(|p| (p.bin as f32 / 64.0 * 7.8125 - hz).abs() < 8.0);
        assert!(near(1, 1000.0) && near(2, 3000.0));
        let m = fingerprint(&samples);
        let word = |i: usize| u32::from_le_bytes(m[i..i + 4].try_into().unwrap());
        assert_eq!((word(0), word(4), word(8) as usize, m.len() % 4), (0xcafe_2580, crc32(&m[8..]), m.len() - 48, 0));
        let id = uuid();
        assert!(id.len() == 36 && id.as_bytes()[14] == b'4' && id != uuid());
    }

    #[test]
    fn reads_answers() {
        let v = json!({"track": {"title": "Song", "subtitle": "Band", "url": "https://www.shazam.com/track/1/song",
            "sections": [{"type": "SONG", "metadata": [{"title": "Album", "text": "Disc"}]}]}});
        assert_eq!(parse_song(&v), Some(Song { title: "Song".into(), artist: "Band".into(), album: "Disc".into(), link: "https://www.shazam.com/track/1/song".into() }));
        assert_eq!(parse_song(&json!({"matches": []})), None);

        let v = json!({"title": "T", "duration": 60, "width": 640, "height": 360, "available_at": 7, "track": "Song", "artists": ["A", "B"],
            "requested_formats": [{"url": "https://a/v", "width": 640, "height": 360}, {"url": "https://a/s", "http_headers": {"Referer": "https://a/", "X": "a\r\nb"}}]});
        let s = parse_source(&v).unwrap();
        assert_eq!((s.picture.as_str(), s.sound.as_str(), s.headers.as_str()), ("https://a/v", "https://a/s", "Referer: https://a/\r\n"));
        assert_eq!((s.ready, s.listed.unwrap().artist.as_str()), (7, "A, B"));
        assert!(parse_source(&json!({"duration": 5, "url": "file:///etc/passwd"})).is_err());
        assert!(parse_source(&json!({"is_live": true, "duration": 5, "url": "https://a"})).is_err());
    }

    /// Asks Shazam: FILE=song.mp3 AT=30 cargo test names_a_song -- --ignored --nocapture
    /// Or with a page: PAGE=https://… AT=30
    #[test]
    #[ignore]
    fn names_a_song() {
        let at = std::env::var("AT").ok().and_then(|t| t.parse().ok()).unwrap_or(0.0);
        let source = match std::env::var("PAGE") {
            Ok(page) => {
                let (send, get) = std::sync::mpsc::channel();
                let mut child = open(&page, &crate::settings::defaults(), move |r| { let _ = send.send(r); }).unwrap();
                let found = get.recv().unwrap().unwrap();
                let _ = child.wait();
                println!("{} | {:?} | listed: {:?}", found.title, found.info, found.listed);
                found
            }
            _ => Source { sound: std::env::var("FILE").unwrap(), ..Default::default() },
        };
        println!("{:?}", find(&source, at).unwrap());
    }
}
