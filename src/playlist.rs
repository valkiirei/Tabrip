//! Reads the list of videos on a page. The videos themselves are not downloaded here.

use crate::queue::{Video, folder_name, lines, reason};
use crate::tools;
use std::collections::HashSet;
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread;

// ponytail: a YouTube mix has no end, so stop at this number. Raise it for larger playlists.
const LIMIT: &str = "2000";

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub length: String,
    pub playlist: String,
    pub url: String,
    pub title: String,
    pub number: usize,
    pub pick: usize,
}

impl Entry {
    pub fn available(&self) -> bool {
        !matches!(self.title.as_str(), "[Private video]" | "[Deleted video]")
    }

    pub fn video(&self) -> Video {
        Video { url: self.url.clone(), title: self.title.clone(), number: self.number, pick: self.pick }
    }
}

/// `found` gets each video. `end` gets the reason when the list could not be read.
pub fn read(
    page: String,
    found: impl Fn(Entry) + Send + 'static,
    end: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Child, String> {
    let program = tools::yt_dlp().ok_or("yt-dlp is not installed")?;
    let mut c = tools::command(program);
    c.args(["--ignore-config", "--flat-playlist", "--yes-playlist", "--encoding", "utf-8", "--color", "never"]);
    c.args(["--playlist-end", LIMIT, "--print", FORMAT]);
    if let Some(deno) = tools::deno() {
        c.arg("--js-runtimes").arg(format!("deno:{}", deno.display()));
    }
    let mut child = c.args(["--", &page]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    thread::spawn(move || {
        let error = thread::spawn(move || lines(err).filter(|l| l.starts_with("ERROR:")).last().map(|l| reason(&l)));
        lines(out).filter_map(|l| parse(&l, &page)).for_each(found);
        end(error.join().unwrap_or_default());
    });
    Ok(child)
}

const FORMAT: &str = "%(playlist_index)s\t%(_type)s\t%(id)s\t%(duration_string|)s\t%(playlist_title,playlist_id|Playlist)s\t%(url)s\t%(title,id)s";

fn parse(line: &str, page: &str) -> Option<Entry> {
    let f: Vec<&str> = line.splitn(7, '\t').collect();
    let [index, kind, id, length, playlist, url, title] = f[..] else { return None };
    let number = index.parse().unwrap_or(0);
    // Only a link has an address of its own. Get all other videos through the page.
    let link = number > 0 && kind.starts_with("url") && url.contains("://");
    Some(Entry {
        id: id.into(),
        length: length.into(),
        playlist: playlist.into(),
        url: if link { url } else { page }.into(),
        title: title.into(),
        number,
        pick: if link { 1 } else { number.max(1) },
    })
}

/// The ids of the videos that are in the save folder already. File names end with "[id].ext".
pub fn saved(folder: &Path, playlist: &str) -> HashSet<String> {
    let names = [folder.to_path_buf(), folder.join(folder_name(playlist))];
    let files = names.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten();
    files.filter_map(|f| id_in(&f.file_name().to_string_lossy()).map(String::from)).collect()
}

fn id_in(name: &str) -> Option<&str> {
    let (stem, _) = name.rsplit_once('.')?;
    stem.strip_suffix(']')?.rsplit_once(" [").map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entries() {
        let e = parse("3\turl\tabc\t1:02\tMix\thttps://y.t/abc\tA\tB", "https://page.x").unwrap();
        assert_eq!((e.url.as_str(), e.pick, e.number, e.title.as_str()), ("https://y.t/abc", 1, 3, "A\tB"));
        let e = parse("3\tvideo\tabc\t\tMix\thttps://cdn/x.mp4\tA", "https://page.x").unwrap();
        assert_eq!((e.url.as_str(), e.pick), ("https://page.x", 3));
        let e = parse("NA\tvideo\tabc\t\tPlaylist\thttps://cdn/x.mp4\tA", "https://page.x").unwrap();
        assert_eq!((e.url.as_str(), e.pick, e.number), ("https://page.x", 1, 0));
    }

    #[test]
    fn finds_ids_in_file_names() {
        assert_eq!(id_in("001 A [live] [a-_1].mkv"), Some("a-_1"));
        assert_eq!(id_in("notes.txt"), None);
    }
}
