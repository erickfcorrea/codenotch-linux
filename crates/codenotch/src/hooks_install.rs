//! Merges `codenotch-hook` into ~/.claude/settings.json without overwriting the user's own hooks.
//! Identification: the command contains "codenotch-hook". A timestamped backup is written first.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// (Claude Code event name, whether it needs a matcher, the internal event reported to Codenotch)
const WIRING: &[(&str, bool, &str)] = &[
    ("SessionStart", false, "session_start"),
    ("UserPromptSubmit", false, "running"),
    ("PreToolUse", true, "running"),
    ("PostToolUse", true, "running"),
    ("Notification", false, "attention"),
    ("Stop", false, "done"),
    ("SessionEnd", false, "session_end"),
];

fn settings_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("settings.json"))
}

fn find_hook_binary() -> Result<PathBuf, String> {
    let sibling = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("cannot locate the program directory")?
        .join("codenotch-hook");
    if sibling.is_file() {
        return if std::env::var_os("APPIMAGE").is_some() { keep_outside_appimage(&sibling) } else { Ok(sibling) };
    }
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin").join("codenotch-hook");
        if local_bin.is_file() {
            return Ok(local_bin);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("codenotch-hook");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(format!("missing {}", sibling.display()))
}

/// An AppImage is mounted under a new /tmp path on every run, so a hook command pointing inside it
/// is dead as soon as the app quits. The binary is copied to where the user installer puts it.
fn keep_outside_appimage(hook: &Path) -> Result<PathBuf, String> {
    let dir = dirs::data_local_dir().ok_or("cannot find the user data directory")?.join("codenotch");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join("codenotch-hook");
    // Through a rename: a hook that is running right now makes the file itself unwritable
    let staged = dir.join(format!("codenotch-hook.{}", std::process::id()));
    std::fs::copy(hook, &staged).map_err(|e| e.to_string())?;
    std::fs::rename(&staged, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

fn is_ours(entry: &Value) -> bool {
    entry["hooks"]
        .as_array()
        .map(|hs| {
            hs.iter().any(|h| {
                h["command"]
                    .as_str()
                    .map(|c| c.contains("codenotch-hook") || c.contains("eatbean-hook") || c.contains("pacman-hook"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// The user's settings, or `{}` when there is no file yet. A file that is there but cannot be read
/// or parsed is an error: treating it as empty would write the user's own settings away.
fn load(path: &Path) -> Result<Value, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err(format!("{} is not a JSON object; nothing was changed", path.display())),
        Err(e) => Err(format!("{} is not valid JSON ({e}); fix it and try again, nothing was changed", path.display())),
    }
}

fn backup_and_write(path: &PathBuf, root: &Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = std::fs::copy(path, path.with_extension(format!("json.codenotch-bak-{ts}")));
    }
    let txt = serde_json::to_string_pretty(root).map_err(|e| e.to_string())?;
    std::fs::write(path, txt).map_err(|e| e.to_string())
}

pub fn is_installed() -> bool {
    settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.contains("codenotch-hook"))
        .unwrap_or(false)
}

pub fn install() -> Result<String, String> {
    let path = settings_path().ok_or("cannot find the user directory")?;
    let hook_exe = find_hook_binary()?;

    let mut root = load(&path)?;
    if !root["hooks"].is_object() {
        root["hooks"] = json!({});
    }

    for (event, need_matcher, internal) in WIRING {
        let arr = root["hooks"][*event].as_array().cloned().unwrap_or_default();
        let mut arr: Vec<Value> = arr.into_iter().filter(|e| !is_ours(e)).collect();
        let cmd = format!("\"{}\" {}", hook_exe.display(), internal);
        let mut entry = json!({
            "hooks": [{ "type": "command", "command": cmd, "timeout": 5 }]
        });
        if *need_matcher {
            entry["matcher"] = json!("*");
        }
        arr.push(entry);
        root["hooks"][*event] = json!(arr);
    }

    backup_and_write(&path, &root)?;
    Ok(format!("wrote {} ({} events)", path.display(), WIRING.len()))
}

pub fn uninstall() -> Result<String, String> {
    let path = settings_path().ok_or("cannot find the user directory")?;
    if !path.exists() {
        return Ok("settings.json does not exist, nothing to uninstall".into());
    }
    let mut root = load(&path)?;
    let Some(hooks) = root["hooks"].as_object_mut() else {
        return Ok("no hooks configuration found".into());
    };
    let mut removed = 0;
    for (_, v) in hooks.iter_mut() {
        if let Some(arr) = v.as_array() {
            let filtered: Vec<Value> = arr.iter().filter(|e| !is_ours(e)).cloned().collect();
            removed += arr.len() - filtered.len();
            *v = json!(filtered);
        }
    }
    backup_and_write(&path, &root)?;
    Ok(format!("removed {removed} Codenotch hook(s)"))
}

#[cfg(test)]
mod tests {
    use super::load;

    #[test]
    fn unreadable_settings_are_refused_instead_of_replaced() {
        let path = std::env::temp_dir().join(format!("cn-settings-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(load(&path).unwrap(), serde_json::json!({}), "no file yet is an empty one");
        std::fs::write(&path, r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(load(&path).unwrap()["theme"], "dark");
        for broken in [r#"{"theme":"dark",}"#, "[1]"] {
            std::fs::write(&path, broken).unwrap();
            assert!(load(&path).is_err(), "{broken} must not read as empty settings");
        }
        let _ = std::fs::remove_file(&path);
    }
}
