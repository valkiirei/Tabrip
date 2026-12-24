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
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    let base = base.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(base.join("tabrip").join("settings.json"))
}

pub fn load() -> Settings {
    path().and_then(|p| fs::read_to_string(p).ok()).map_or_else(defaults, |text| parse(&text))
}

/// Uses the default for each value that is missing, so an old file works with a new version.
fn parse(text: &str) -> Settings {
    let mut all = serde_json::to_value(defaults()).unwrap();
    if let (Value::Object(all), Ok(Value::Object(saved))) = (&mut all, serde_json::from_str(text)) {
        all.extend(saved);
    }
    let mut s: Settings = serde_json::from_value(all).unwrap_or_else(|_| defaults());
    s.preset = s.preset.clamp(0, 2);
    s.accent = s.accent.clamp(0, 5);
    s.radius = s.radius.clamp(0.0, 20.0);
    s.motion = s.motion.clamp(0, 2);
    s.text_size = s.text_size.clamp(0, 2);
    s.parallel = s.parallel.clamp(1, 5);
    s
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    let Some(path) = path() else { return Ok(()) };
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, serde_json::to_string_pretty(settings)?)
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
