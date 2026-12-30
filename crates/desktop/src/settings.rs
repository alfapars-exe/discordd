//! `app-settings.json`: the same keys and defaults as electron/settings.ts.
//! The file is kept as a JSON object, so keys this version does not know
//! survive a write.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

use crate::files::write_atomic;
use crate::validate::type_of;

const DEFAULTS: &[(&str, bool)] = &[
    ("openAtLogin", false),
    ("startMinimized", false),
    ("closeToTray", true),
    ("transparentBackground", false),
    ("hardwareAcceleration", true),
    ("diagnosticVerbose", false),
];

/// Verbose diagnostics have a contract member of their own.
const RENDERER_CANNOT_SET: &str = "diagnosticVerbose";

/// In device-independent pixels; see bounds.rs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub is_maximized: bool,
}

pub struct Settings {
    path: PathBuf,
    values: Map<String, Value>,
}

impl Settings {
    /// A missing or damaged file means the defaults.
    pub fn load(path: PathBuf) -> Self {
        let stored = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let mut values = match stored {
            Some(Value::Object(values)) => values,
            _ => Map::new(),
        };
        for (key, default) in DEFAULTS {
            if !values.get(*key).is_some_and(Value::is_boolean) {
                values.insert((*key).into(), Value::Bool(*default));
            }
        }
        Self { path, values }
    }

    pub fn flag(&self, key: &str) -> bool {
        self.values
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn bounds(&self) -> Option<WindowBounds> {
        serde_json::from_value(self.values.get("windowBounds")?.clone()).ok()
    }

    pub fn set_bounds(&mut self, bounds: WindowBounds) -> Result<(), String> {
        self.values.insert("windowBounds".into(), json!(bounds));
        self.save()
    }

    /// What the renderer reads; `open_at_login` is what Windows says now.
    pub fn snapshot(&mut self, open_at_login: bool) -> Value {
        self.values
            .insert("openAtLogin".into(), open_at_login.into());
        Value::Object(self.values.clone())
    }

    /// Checks a renderer request without changing anything.
    pub fn check<'a>(key: &'a Value, value: &Value) -> Result<(&'a str, bool), String> {
        let known = key.as_str().filter(|key| {
            *key != RENDERER_CANNOT_SET && DEFAULTS.iter().any(|(name, _)| name == key)
        });
        let Some(name) = known else {
            let shown = key.as_str().map_or_else(|| key.to_string(), str::to_owned);
            return Err(format!("unknown app setting: {shown}"));
        };
        let flag = value.as_bool().ok_or_else(|| {
            format!(
                "invalid value for {name}: expected boolean, got {}",
                type_of(value)
            )
        })?;
        Ok((name, flag))
    }

    pub fn set(&mut self, key: &str, value: bool) -> Result<(), String> {
        self.values.insert(key.into(), value.into());
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_vec_pretty(&self.values).map_err(|e| e.to_string())?;
        write_atomic(&self.path, &text).map_err(|e| format!("settings could not be saved: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    fn on_disk(path: &std::path::Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).expect("file")).expect("json")
    }

    #[test]
    fn missing_or_damaged_file_gives_the_defaults() {
        let dir = test_dir("settings");
        let path = dir.join("app-settings.json");
        for content in [
            None,
            Some("{ not json"),
            Some("[1]"),
            Some(r#"{"closeToTray":"no"}"#),
        ] {
            if let Some(content) = content {
                std::fs::write(&path, content).expect("write");
            }
            let settings = Settings::load(path.clone());
            for (key, default) in DEFAULTS {
                assert_eq!(settings.flag(key), *default, "{key} with {content:?}");
            }
            assert_eq!(settings.bounds(), None);
        }
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn writes_keep_unknown_keys_and_survive_a_reload() {
        let dir = test_dir("settings");
        let path = dir.join("app-settings.json");
        std::fs::write(&path, r#"{"futureKey":{"a":[1,2]},"startMinimized":true}"#).expect("write");
        let mut settings = Settings::load(path.clone());
        settings.set("closeToTray", false).expect("save");
        let bounds = WindowBounds {
            x: -5.0,
            y: 6.0,
            width: 1000.0,
            height: 700.0,
            is_maximized: true,
        };
        settings.set_bounds(bounds).expect("save");
        assert_eq!(on_disk(&path)["futureKey"], json!({"a": [1, 2]}));
        assert_eq!(on_disk(&path)["windowBounds"]["isMaximized"], json!(true));
        let settings = Settings::load(path);
        assert!(!settings.flag("closeToTray"));
        assert!(settings.flag("startMinimized"));
        assert_eq!(settings.bounds(), Some(bounds));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn the_renderer_may_set_only_the_five_flags() {
        for key in [
            "openAtLogin",
            "startMinimized",
            "closeToTray",
            "transparentBackground",
            "hardwareAcceleration",
        ] {
            assert_eq!(Settings::check(&json!(key), &json!(true)), Ok((key, true)));
        }
        for key in [
            json!("diagnosticVerbose"),
            json!("windowBounds"),
            json!("toString"),
            json!("__proto__"),
            json!("constructor"),
            json!(5),
            json!(null),
        ] {
            let error = Settings::check(&key, &json!(true)).unwrap_err();
            assert!(error.starts_with("unknown app setting: "), "{error}");
        }
        assert_eq!(
            Settings::check(&json!("closeToTray"), &json!("true")).unwrap_err(),
            "invalid value for closeToTray: expected boolean, got string"
        );
        for value in [json!(1), json!(null), json!({})] {
            assert!(Settings::check(&json!("closeToTray"), &value).is_err());
        }
    }

    #[test]
    fn auto_start_is_read_from_the_system() {
        let dir = test_dir("settings");
        let mut settings = Settings::load(dir.join("app-settings.json"));
        assert_eq!(settings.snapshot(true)["openAtLogin"], json!(true));
        assert_eq!(settings.snapshot(false)["openAtLogin"], json!(false));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
