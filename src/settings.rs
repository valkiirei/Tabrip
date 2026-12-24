use crate::Settings;
use serde_json::Value;
use std::{fs, path::PathBuf};

pub fn defaults() -> Settings {
    Settings {
        preset: 0,
        light: false,
        accent: 0,
        radius: 10.0,
        motion: 2,
        text_size: 1,
        compact: false,
        labels: false,
        watch: true,
        on_top: false,
        parallel: 3,
        auto_clear: false,
        folder: default_folder().to_string_lossy().as_ref().into(),
        channel_folders: false,
        playlist_folders: true,
        audio: 0,
        quality: 0,
        subtitles: false,
        details: true,
        skip_sponsors: false,
        notify: true,
        preview: true,
        advanced: false,
        codec: 0,
        container: 0,
        resolution: 0,
        frame_rate: 0,
        parts: 1,
        speed: 0,
        cookies: false,
        extra: Default::default(),
        ring: false,
        tall: false,
        music_tags: false,
        sites: true,
        offers: true,
        hotkey: 1,
        tray: false,
        autostart: false,
        auto_update: true,
        language: 0,
    }
}

// ponytail: assumes the standard Downloads folder. The user can choose another one in Settings.
fn default_folder() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join("Downloads")
}

/// The folder for the settings and the queue.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    base.unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".config")).join("tabrip")
}

fn path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn load() -> Settings {
    fs::read_to_string(path()).map_or_else(|_| defaults(), |text| parse(&text))
}

/// Uses the default for each value that is missing, so an old file works with a new version.
fn parse(text: &str) -> Settings {
    let mut all = serde_json::to_value(defaults()).unwrap();
    if let (Value::Object(all), Ok(Value::Object(saved))) = (&mut all, serde_json::from_str(text)) {
        all.extend(saved);
    }
    let mut s: Settings = serde_json::from_value(all).unwrap_or_else(|_| defaults());
    s.preset = s.preset.clamp(0, 3);
    s.language = s.language.clamp(0, 3);
    s.hotkey = s.hotkey.clamp(0, 3);
    s.accent = s.accent.clamp(0, 5);
    s.radius = s.radius.clamp(0.0, 20.0);
    s.motion = s.motion.clamp(0, 2);
    s.text_size = s.text_size.clamp(0, 2);
    s.parallel = s.parallel.clamp(1, 5);
    s.audio = s.audio.clamp(0, 2);
    s.quality = s.quality.clamp(0, 3);
    s.codec = s.codec.clamp(0, 3);
    s.container = s.container.clamp(0, 2);
    s.resolution = s.resolution.clamp(0, 4);
    s.frame_rate = s.frame_rate.clamp(0, 1);
    s.parts = s.parts.clamp(0, 3);
    s.speed = s.speed.clamp(0, 3);
    if s.folder.is_empty() {
        s.folder = defaults().folder;
    }
    s
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    fs::create_dir_all(data_dir())?;
    fs::write(path(), serde_json::to_string_pretty(settings)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_good_values_and_repairs_bad_ones() {
        let mut s = defaults();
        s.accent = 4;
        s.compact = true;
        assert_eq!(parse(&serde_json::to_string(&s).unwrap()), s);
        assert_eq!(parse("not json"), defaults());
        assert_eq!(parse(r#"{"light": "yes"}"#), defaults());
        let s = parse(r#"{"parallel": 99, "light": true, "unknown": 1}"#);
        assert_eq!((s.parallel, s.light, s.radius), (5, true, 10.0));
    }
}
