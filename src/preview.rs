//! Gets the thumbnail and the length of a YouTube video, without a start of yt-dlp for each tab.

use crate::tools;
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::process::Stdio;

/// The video id in a YouTube address from `tab::normalize`.
pub fn id(url: &str) -> Option<&str> {
    let (host, path) = url.split_once("://")?.1.split_once('/')?;
    let host = host.trim_start_matches("www.").trim_start_matches("m.");
    let rest = match host {
        "youtu.be" => path,
        "youtube.com" | "music.youtube.com" => ["shorts/", "live/"]
            .iter()
            .find_map(|p| path.strip_prefix(p))
            .or_else(|| path.strip_prefix("watch?")?.split('&').find_map(|q| q.strip_prefix("v=")))?,
        _ => return None,
    };
    let id = rest.split(['?', '&', '/', '#']).next()?;
    (id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))).then_some(id)
}

pub fn thumbnail(id: &str) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let url = format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg");
    let out = tools::curl().args(["-fsS", "--max-time", "10", "--proto", "=https", &url]).output().ok()?;
    let image = image::load_from_memory(&out.stdout).ok()?.into_rgb8();
    Some(SharedPixelBuffer::clone_from_slice(&image, image.width(), image.height()))
}

/// Reads the video page only until the length is found. No length is shown if YouTube changes its page.
pub fn length(id: &str) -> Option<String> {
    use std::io::Read;
    let url = format!("https://www.youtube.com/watch?v={id}");
    let mut p = tools::curl()
        .args(["-fsS", "--max-time", "15", "--proto", "=https", &url])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let (mut page, mut out) = (vec![], p.stdout.take()?);
    let mut buf = [0; 65536];
    let mut found = None;
    while let Ok(n @ 1..) = out.read(&mut buf) {
        // The text can be split between two reads, so look a little further back.
        let from = page.len().saturating_sub(64);
        page.extend_from_slice(&buf[..n]);
        found = seconds(&String::from_utf8_lossy(&page[from..]));
        if found.is_some() {
            break;
        }
    }
    let _ = p.kill();
    let _ = p.wait();
    found.filter(|s| *s > 0).map(crate::queue::clock)
}

fn seconds(page: &str) -> Option<u64> {
    let (number, _) = page.split_once("\"lengthSeconds\":\"")?.1.split_once('"')?;
    number.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ids_and_length() {
        for url in ["https://youtube.com/watch?list=a&v=aqz-KE-bpKQ&t=1", "https://youtu.be/aqz-KE-bpKQ?si=1", "https://www.youtube.com/shorts/aqz-KE-bpKQ"] {
            assert_eq!(id(url), Some("aqz-KE-bpKQ"), "{url}");
        }
        assert_eq!(id("https://youtube.com/watch?v=../../../etc"), None);
        assert_eq!(id("https://vimeo.com/watch?v=aqz-KE-bpKQ"), None);
        assert_eq!(seconds(r#"x"lengthSeconds":"635","y"#), Some(635));
        assert_eq!(seconds(r#"x"lengthSeconds":"63"#), None);
    }
}
