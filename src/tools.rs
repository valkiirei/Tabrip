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

/// True when GitHub has another version than ours. It looks once a day at most.
pub fn yt_dlp_is_old() -> bool {
    let mark = dir().join("checked");
    let recent = fs::metadata(&mark).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if !dir().join("yt-dlp").is_dir() || recent.is_some_and(|t| t.as_secs() < 86_400) {
        return false;
    }
    let Ok((newest, _)) = release("yt-dlp/yt-dlp") else { return false };
    let _ = fs::write(&mark, "");
    version().is_some_and(|v| v != newest)
}

/// The name of the newest version, and its files.
fn release(repo: &str) -> Result<(String, serde_json::Value), String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let out = curl().args(["-fsSL", "--max-time", "15", "--proto", "=https", "-A", "tabrip", &url]).output();
    let v: serde_json::Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
    let tag = v["tag_name"].as_str().ok_or("No published version found")?;
    Ok((tag.trim_start_matches('v').into(), v["assets"].clone()))
}

const REPO: &str = "valkiirei/Tabrip";
const EXE: &str = "tabrip.exe";

fn newer(new: &str, old: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u32>>();
    parts(new) > parts(old)
}

/// The version that the user can update to.
pub fn app_update() -> Result<Option<String>, String> {
    let (tag, _) = release(REPO)?;
    Ok(newer(&tag, env!("CARGO_PKG_VERSION")).then_some(tag))
}

/// Replaces this exe file with the newest one. The user must then start the app again.
pub fn install_app_update() -> Result<PathBuf, String> {
    let text = |e: std::io::Error| format!("Could not update tabrip: {e}");
    let (_, files) = release(REPO)?;
    let file = files.as_array().into_iter().flatten().find(|f| f["name"] == EXE).ok_or("The new version has no exe file")?;
    let url = file["browser_download_url"].as_str().unwrap_or_default();
    // GitHub gives the checksum of each file. Do not install a file that has none.
    let sum = file["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).ok_or("The new version has no checksum")?;
    let exe = std::env::current_exe().map_err(text)?;
    let (new, old) = (exe.with_extension("new"), exe.with_extension("old"));
    run(curl().args(["-fsSL", "--retry", "3", "--proto", "=https", "-o"]).arg(&new).arg(url), "tabrip")?;
    let out = command(system("certutil.exe")).arg("-hashfile").arg(&new).arg("SHA256").output().map_err(text)?;
    if !String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim().eq_ignore_ascii_case(sum)) {
        let _ = fs::remove_file(&new);
        return Err("The new version was damaged on the way. Try again".into());
    }
    // Windows cannot replace a program that runs, but it can rename it.
    let _ = fs::remove_file(&old);
    fs::rename(&exe, &old).map_err(text)?;
    if let Err(e) = fs::rename(&new, &exe) {
        let _ = fs::rename(&old, &exe);
        return Err(text(e));
    }
    Ok(exe)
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

pub fn windows_dir() -> PathBuf {
    std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()).into()
}

// Git for Windows also has a tar, which cannot open zip files, so use the full path.
fn system(exe: &str) -> PathBuf {
    windows_dir().join("System32").join(exe)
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

#[cfg(test)]
mod tests {
    /// If this fails, run `python3 installer/licenses.py`.
    #[test]
    fn licenses_match_the_packages() {
        let lock = include_str!("../Cargo.lock").replace("\r\n", "\n");
        let packages: Vec<_> = include_str!("../licenses.txt").lines().filter_map(|l| l.strip_prefix("Package ")).collect();
        assert!(include_str!("../ui/app.slint").contains(&format!("and {} packages", packages.len())));
        for p in packages {
            let (name, rest) = p.split_once(' ').unwrap();
            let version = rest.split(' ').next().unwrap();
            assert!(lock.contains(&format!("name = \"{name}\"\nversion = \"{version}\"\n")), "{p}");
        }
    }

    #[test]
    fn compares_versions() {
        assert!(super::newer("0.10.0", "0.9.9") && super::newer("1.0", "0.9.9"));
        assert!(!super::newer("0.4.0", "0.4.0") && !super::newer("0.3.9", "0.4.0"));
    }
}
