//! Gets yt-dlp, ffmpeg and Deno. yt-dlp needs Deno for full YouTube support.

use std::{ffi::OsStr, fs, path::{Path, PathBuf}, process::{Command, Stdio}};

const YT_DLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_win.zip";
const FFMPEG: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";
const DENO: &str = "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip";

/// Starts a program without a console window.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    c
}

fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("tabrip").join("tools")
}

/// Our own copy if there is one. If not, the copy that the user installed.
fn find(ours: &str, name: &str) -> Option<PathBuf> {
    let ours = dir().join(ours);
    if ours.is_file() {
        return Some(ours);
    }
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(&name)).find(|p| p.is_file())
}

pub fn yt_dlp() -> Option<PathBuf> {
    find("yt-dlp/yt-dlp.exe", "yt-dlp")
}

pub fn ffmpeg() -> Option<PathBuf> {
    find("ffmpeg/ffmpeg.exe", "ffmpeg")
}

pub fn deno() -> Option<PathBuf> {
    find("deno/deno.exe", "deno")
}

pub fn ready() -> bool {
    yt_dlp().is_some() && ffmpeg().is_some() && (cfg!(not(windows)) || deno().is_some())
}

/// Gets each tool that is missing. `say` receives a short text for the user.
pub fn install(say: impl Fn(&str)) -> Result<(), String> {
    if ready() {
        return Ok(());
    }
    if yt_dlp().is_none() {
        say("Getting yt-dlp (1 of 3, 24 MB)");
        fetch(YT_DLP, "yt-dlp", &[])?;
    }
    if deno().is_none() {
        say("Getting Deno (2 of 3, 44 MB)");
        fetch(DENO, "deno", &[])?;
    }
    if ffmpeg().is_none() {
        say("Getting ffmpeg (3 of 3, 206 MB)");
        fetch(FFMPEG, "ffmpeg", &["--strip-components=2", "*/bin/ffmpeg.exe", "*/bin/ffprobe.exe"])?;
    }
    Ok(())
}

pub fn update_yt_dlp() -> Result<(), String> {
    fetch(YT_DLP, "yt-dlp", &[])
}

pub fn version() -> Option<String> {
    let out = command(yt_dlp()?).args(["--ignore-config", "--version"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Windows includes curl and tar, so the app needs no code of its own to download and unzip.
fn fetch(url: &str, name: &str, tar_args: &[&str]) -> Result<(), String> {
    if cfg!(not(windows)) {
        return Err(format!("Install {name} first"));
    }
    let text = |e: std::io::Error| format!("Could not install {name}: {e}");
    let (dir, new) = (dir(), dir().join(format!("{name}.new")));
    let zip = dir.join(format!("{name}.zip"));
    let _ = fs::remove_dir_all(&new);
    fs::create_dir_all(&new).map_err(text)?;
    run(curl().args(["-fsSL", "--retry", "3", "--proto", "=https", "-o"]).arg(&zip).arg(url), name)?;
    run(command(system("tar.exe")).arg("-xf").arg(&zip).arg("-C").arg(&new).args(tar_args), name)?;
    let _ = fs::remove_file(&zip);
    let target = dir.join(name);
    if target.exists() {
        fs::remove_dir_all(&target).map_err(text)?;
    }
    fs::rename(&new, &target).map_err(text)
}

pub fn curl() -> Command {
    command(if cfg!(windows) { system("curl.exe") } else { "curl".into() })
}

// Git for Windows also has a tar, which cannot open zip files, so use the full path.
fn system(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(exe)
}

fn run(c: &mut Command, name: &str) -> Result<(), String> {
    let out = c.output().map_err(|e| format!("Could not install {name}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!("Could not install {name}: {}", why.lines().last().unwrap_or("unknown error")))
}

pub fn open(path: &Path) {
    let _ = command(if cfg!(windows) { "explorer.exe" } else { "xdg-open" }).arg(path).spawn();
}

/// Opens the folder with the file selected.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Windows file names cannot contain a quote, so this argument is safe.
        let _ = command("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    open(path.parent().unwrap_or(path));
}
