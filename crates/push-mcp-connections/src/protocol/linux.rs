use super::*;
use std::process::Command;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    existed: bool,
    lines: Vec<(String, String)>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    effective: Option<String>,
    desktop: Option<Vec<u8>>,
    defaults: Vec<Entry>,
}

fn data_dir() -> Result<PathBuf, String> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|p| Path::new(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
        .ok_or_else(|| "No per-user applications directory".into())
}
fn desktop_path(scheme: &str) -> Result<PathBuf, String> {
    Ok(data_dir()?
        .join("applications")
        .join(format!("push-agent-tray-{scheme}.desktop")))
}
fn paths() -> Result<Vec<PathBuf>, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| Path::new(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .ok_or("No per-user configuration directory")?;
    let applications = data_dir()?.join("applications");
    let mut paths = vec![
        config.join("mimeapps.list"),
        applications.join("mimeapps.list"),
    ];
    for desktop in std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
    {
        if !desktop.is_empty()
            && desktop
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            let file = format!("{}-mimeapps.list", desktop.to_ascii_lowercase());
            paths.extend([config.join(&file), applications.join(&file)]);
        }
    }
    Ok(paths)
}
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) if bytes.len() <= 1024 * 1024 => Ok(Some(bytes)),
        Ok(_) => Err("Protocol association file is too large to preserve".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("Cannot inspect protocol associations".into()),
    }
}
fn associations(text: &str, scheme: &str) -> Vec<(String, String)> {
    let key = format!("x-scheme-handler/{scheme}=");
    let mut section = "";
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
        } else if line.starts_with(&key) {
            entries.push((section.into(), line.into()));
        }
    }
    entries
}
fn replace(text: &str, scheme: &str, entries: &[(String, String)]) -> String {
    let key = format!("x-scheme-handler/{scheme}=");
    let mut remaining = entries.to_vec();
    let mut out = String::new();
    for line in text.lines() {
        if line.trim().starts_with(&key) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if line.trim().starts_with('[') {
            remaining.retain(|(section, value)| {
                if section == line.trim() {
                    out.push_str(value);
                    out.push('\n');
                    false
                } else {
                    true
                }
            });
        }
    }
    for (section, value) in remaining {
        out.push('\n');
        out.push_str(&section);
        out.push('\n');
        out.push_str(&value);
        out.push('\n');
    }
    out
}
fn query(scheme: &str) -> Result<Option<String>, String> {
    let output = Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
        .output()
        .map_err(|_| "xdg-mime is required for per-user protocol registration")?;
    if !output.status.success() {
        return Err("Cannot query per-user protocol handler".into());
    }
    let value =
        String::from_utf8(output.stdout).map_err(|_| "Invalid protocol handler response")?;
    let value = value.trim();
    Ok((!value.is_empty()).then(|| value.to_owned()))
}
pub(super) fn snapshot(scheme: &str) -> Result<Snapshot, String> {
    let mut defaults = Vec::new();
    for path in paths()? {
        let bytes = read(&path)?;
        let text = std::str::from_utf8(bytes.as_deref().unwrap_or_default())
            .map_err(|_| "Cannot preserve non-UTF8 MIME associations")?;
        defaults.push(Entry {
            path,
            existed: bytes.is_some(),
            lines: associations(text, scheme),
        });
    }
    Ok(Snapshot {
        effective: query(scheme)?,
        desktop: read(&desktop_path(scheme)?)?,
        defaults,
    })
}
pub(super) fn handler(value: &Snapshot) -> Option<String> {
    value.effective.clone().or_else(|| {
        value
            .desktop
            .as_ref()
            .map(|_| "an existing desktop entry".into())
    })
}
pub(super) fn desired(scheme: &str, exe: &Path, current: &Snapshot) -> Result<Snapshot, String> {
    let exe = exe.to_str().ok_or("Executable path is not UTF8")?;
    if exe.contains(['\0', '\r', '\n']) {
        return Err("Unsafe executable path".into());
    }
    let escaped = exe
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    // xdg-mime's generic query misparses a quoted executable as a literal filename.
    // env is not a shell: the desktop launcher still passes exactly one URI argument.
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=push-agent-tray OAuth callback\nExec=/usr/bin/env -- \"{escaped}\" --oauth-callback %u\nNoDisplay=true\nTerminal=false\nMimeType=x-scheme-handler/{scheme};\n"
    );
    let id = format!("push-agent-tray-{scheme}.desktop");
    let mut defaults = current.defaults.clone();
    for (n, entry) in defaults.iter_mut().enumerate() {
        if n == 0 || !entry.lines.is_empty() {
            entry.lines.retain(|(s, _)| s != "[Default Applications]");
            entry.lines.insert(
                0,
                (
                    "[Default Applications]".into(),
                    format!("x-scheme-handler/{scheme}={id}"),
                ),
            );
            entry.existed = true;
        }
    }
    Ok(Snapshot {
        effective: Some(id),
        desktop: Some(desktop.into_bytes()),
        defaults,
    })
}
pub(super) fn owned(current: &Snapshot, installed: &Snapshot) -> bool {
    current.desktop == installed.desktop
        && current
            .defaults
            .iter()
            .map(|e| &e.lines)
            .eq(installed.defaults.iter().map(|e| &e.lines))
}
pub(super) fn apply(scheme: &str, value: &Snapshot) -> Result<(), String> {
    let path = desktop_path(scheme)?;
    if let Some(bytes) = &value.desktop {
        std::fs::create_dir_all(path.parent().unwrap())
            .map_err(|_| "Cannot create applications directory")?;
        std::fs::write(&path, bytes).map_err(|_| "Cannot write per-user desktop entry")?;
    } else if path.exists() {
        std::fs::remove_file(&path).map_err(|_| "Cannot remove per-user desktop entry")?;
    }
    for entry in &value.defaults {
        let bytes = read(&entry.path)?.unwrap_or_default();
        let old = std::str::from_utf8(&bytes).map_err(|_| "Cannot preserve MIME associations")?;
        let new = replace(old, scheme, &entry.lines);
        if !entry.existed
            && new
                .lines()
                .all(|l| l.trim().is_empty() || l.trim().starts_with('['))
        {
            if entry.path.exists() {
                std::fs::remove_file(&entry.path)
                    .map_err(|_| "Cannot restore MIME associations")?;
            }
        } else if new != old {
            std::fs::create_dir_all(entry.path.parent().unwrap())
                .map_err(|_| "Cannot create MIME directory")?;
            std::fs::write(&entry.path, new).map_err(|_| "Cannot restore MIME associations")?;
        }
    }
    if value.desktop.is_some()
        && value.effective.as_deref() == path.file_name().and_then(|s| s.to_str())
    {
        let status = Command::new("xdg-mime")
            .args([
                "default",
                value.effective.as_deref().unwrap(),
                &format!("x-scheme-handler/{scheme}"),
            ])
            .status()
            .map_err(|_| "Cannot register per-user protocol handler")?;
        if !status.success() {
            return Err("Cannot register per-user protocol handler".into());
        }
    }
    Ok(())
}
pub(super) fn usable(scheme: &str, _exe: &Path, value: &Snapshot) -> Result<(), String> {
    if value.effective.as_deref() != Some(&format!("push-agent-tray-{scheme}.desktop")) {
        return Err("Desktop environment did not select the tray as protocol handler; select it in Default Applications".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_only_our_scheme_preserving_other_app_associations() {
        let text = "[Default Applications]\nx-scheme-handler/com.example.test=old.desktop;\ntext/plain=editor.desktop;\n";
        let old = associations(text, "com.example.test");
        let changed = replace(
            text,
            "com.example.test",
            &[(
                "[Default Applications]".into(),
                "x-scheme-handler/com.example.test=new.desktop;".into(),
            )],
        );
        let concurrent = changed.replace("editor.desktop", "another.desktop");
        let restored = replace(&concurrent, "com.example.test", &old);
        assert!(restored.contains("com.example.test=old.desktop;"));
        assert!(restored.contains("text/plain=another.desktop;"));
    }
}
