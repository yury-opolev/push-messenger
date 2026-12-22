//! A start closes the files that an older bridge left open to other accounts.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use push_bridge::logging;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_start_closes_its_files_in_a_folder_of_another_use() {
    let folder = std::env::temp_dir().join(format!("push-bridge-{}", uuid::Uuid::new_v4()));
    let logs = folder.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let files = [
        folder.join("state.json"),
        folder.join("config.json"),
        logs.join("bridge.log"),
        logs.join("bridge.log.1"),
    ];
    for file in &files {
        std::fs::write(file, "x").unwrap();
        set_mode(file, 0o664);
    }
    set_mode(&folder, 0o755);
    set_mode(&logs, 0o775);
    logging::init(&folder).unwrap();
    let folders = [mode(&folder), mode(&logs)];
    let files = files.map(|file| mode(&file));
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!((folders, files), ([0o755, 0o775], [0o600; 4]));
}
