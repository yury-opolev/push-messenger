#![allow(unsafe_code)]
use super::*;
use winreg::{RegKey, RegValue, enums::*};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Tree {
    values: Vec<(String, u32, Vec<u8>)>,
    keys: Vec<(String, Tree)>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    local: Option<Tree>,
    effective: Option<String>,
    choice: Option<String>,
}

fn read_tree(key: &RegKey, depth: usize, budget: &mut usize) -> Result<Tree, String> {
    if depth > 16 {
        return Err("Protocol registration is too deep to preserve".into());
    }
    let mut values = Vec::new();
    for value in key.enum_values() {
        let (name, value) = value.map_err(|_| "Cannot read existing protocol values")?;
        *budget = budget
            .checked_sub(name.len() + value.bytes.len())
            .ok_or("Protocol registration is too large to preserve")?;
        values.push((name, value.vtype as u32, value.bytes.into_owned()));
    }
    let mut keys = Vec::new();
    for name in key.enum_keys() {
        let name = name.map_err(|_| "Cannot read existing protocol subkeys")?;
        let subkey = key
            .open_subkey(&name)
            .map_err(|_| "Cannot read existing protocol subkey")?;
        keys.push((name, read_tree(&subkey, depth + 1, budget)?));
    }
    values.sort_by(|a, b| a.0.cmp(&b.0));
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Tree { values, keys })
}

fn write_tree(key: &RegKey, tree: &Tree) -> Result<(), String> {
    for (name, kind, bytes) in &tree.values {
        let vtype = match *kind {
            0 => REG_NONE,
            1 => REG_SZ,
            2 => REG_EXPAND_SZ,
            3 => REG_BINARY,
            4 => REG_DWORD,
            5 => REG_DWORD_BIG_ENDIAN,
            6 => REG_LINK,
            7 => REG_MULTI_SZ,
            8 => REG_RESOURCE_LIST,
            9 => REG_FULL_RESOURCE_DESCRIPTOR,
            10 => REG_RESOURCE_REQUIREMENTS_LIST,
            11 => REG_QWORD,
            _ => return Err("Unsupported registry value type".into()),
        };
        key.set_raw_value(
            name,
            &RegValue {
                vtype,
                bytes: bytes.as_slice().into(),
            },
        )
        .map_err(|_| "Cannot restore protocol registration value")?;
    }
    for (name, tree) in &tree.keys {
        let subkey = key
            .create_subkey(name)
            .map_err(|_| "Cannot restore protocol subkey")?
            .0;
        write_tree(&subkey, tree)?;
    }
    Ok(())
}

fn command(tree: &Tree) -> Option<String> {
    let mut tree = tree;
    for part in ["shell", "open", "command"] {
        tree = &tree
            .keys
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(part))?
            .1;
    }
    let (_, _, bytes) = tree.values.iter().find(|(k, _, _)| k.is_empty())?;
    let wide: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(
        String::from_utf16_lossy(&wide)
            .trim_end_matches('\0')
            .to_owned(),
    )
}

pub(super) fn snapshot(scheme: &str) -> Result<Snapshot, String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let local = match user.open_subkey(format!(r"Software\Classes\{scheme}")) {
        Ok(key) => Some(read_tree(&key, 0, &mut (1024 * 1024))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err("Cannot inspect per-user protocol registration".into()),
    };
    let choice = user
        .open_subkey(format!(
            r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}\UserChoice"
        ))
        .ok()
        .and_then(|k| k.get_value::<String, _>("ProgId").ok());
    let effective = RegKey::predef(HKEY_CLASSES_ROOT)
        .open_subkey(format!(
            r"{}\shell\open\command",
            choice.as_deref().unwrap_or(scheme)
        ))
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .or_else(|| local.as_ref().and_then(command));
    Ok(Snapshot {
        local,
        effective,
        choice,
    })
}

pub(super) fn handler(value: &Snapshot) -> Option<String> {
    value.effective.clone().or_else(|| {
        value
            .local
            .as_ref()
            .map(|_| "an existing application".into())
    })
}

fn string_value(name: &str, value: &str) -> (String, u32, Vec<u8>) {
    (
        name.into(),
        REG_SZ as u32,
        value
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect(),
    )
}

pub(super) fn desired(scheme: &str, exe: &Path, current: &Snapshot) -> Result<Snapshot, String> {
    let exe = exe.to_str().ok_or("Executable path is not Unicode")?;
    if exe.contains(['"', '\0', '\r', '\n']) {
        return Err("Unsafe executable path".into());
    }
    let command = format!("\"{exe}\" --oauth-callback \"%1\"");
    let tree = Tree {
        values: vec![
            string_value("", &format!("URL:{scheme}")),
            string_value("URL Protocol", ""),
        ],
        keys: vec![(
            "shell".into(),
            Tree {
                values: vec![],
                keys: vec![(
                    "open".into(),
                    Tree {
                        values: vec![],
                        keys: vec![(
                            "command".into(),
                            Tree {
                                values: vec![string_value("", &command)],
                                keys: vec![],
                            },
                        )],
                    },
                )],
            },
        )],
    };
    Ok(Snapshot {
        local: Some(tree),
        effective: Some(command),
        choice: current.choice.clone(),
    })
}

pub(super) fn owned(current: &Snapshot, installed: &Snapshot) -> bool {
    current.local == installed.local
}

pub(super) fn apply(scheme: &str, value: &Snapshot) -> Result<(), String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let path = format!(r"Software\Classes\{scheme}");
    match user.delete_subkey_all(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err("Cannot remove per-user protocol registration".into()),
    }
    if let Some(tree) = &value.local {
        let key = user
            .create_subkey(&path)
            .map_err(|_| "Cannot create per-user protocol registration")?
            .0;
        write_tree(&key, tree)?;
    }
    // SAFETY: An association-change notification carries no item pointers.
    unsafe {
        windows_sys::Win32::UI::Shell::SHChangeNotify(
            windows_sys::Win32::UI::Shell::SHCNE_ASSOCCHANGED as i32,
            windows_sys::Win32::UI::Shell::SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
    Ok(())
}

pub(super) fn usable(_scheme: &str, exe: &Path, value: &Snapshot) -> Result<(), String> {
    let expected = format!("\"{}\" --oauth-callback \"%1\"", exe.display());
    if value.effective.as_deref() != Some(&expected) {
        return Err("Windows has a protected default-app choice for this scheme. Select push-agent-tray in Windows Default apps, then retry Sign in.".into());
    }
    Ok(())
}
