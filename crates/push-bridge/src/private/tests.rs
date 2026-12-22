//! The rights of the bridge's folder and files on Unix.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::state::StateFile;
use crate::test_dir::TestDir;
use crate::{logging, private, whole_file};

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn save(state: &StateFile) {
    let change = |state: &mut crate::state::State| state.agent_message_cursor = Some(1);
    state.update(change).unwrap();
}

#[test]
fn a_new_state_file_and_its_folder_are_for_the_user_alone() {
    let dir = TestDir::new();
    let folder = dir.path().join("new");
    let path = folder.join("state.json");
    save(&StateFile::load(&path).unwrap());
    assert_eq!((mode(&folder), mode(&path)), (0o700, 0o600));
}

#[test]
fn a_write_closes_the_file_and_leaves_a_folder_that_was_there() {
    let dir = TestDir::new();
    let folder = dir.mkdir("shared");
    let path = folder.join("state.json");
    std::fs::write(&path, "{}").unwrap();
    set_mode(&path, 0o644);
    set_mode(&folder, 0o755);
    save(&StateFile::load(&path).unwrap());
    assert_eq!((mode(&folder), mode(&path)), (0o755, 0o600));
}

#[test]
fn a_new_log_is_for_the_user_alone() {
    let dir = TestDir::new();
    let folder = dir.path().join("new");
    let log = logging::path(&folder);
    drop(logging::open(&log).unwrap());
    let modes = [&folder, log.parent().unwrap(), &log].map(mode);
    assert_eq!(modes, [0o700, 0o700, 0o600]);
}

/// A folder with files that others can read: the bridge's own and somebody's.
fn open_folder(dir: &TestDir, name: &str) -> PathBuf {
    let folder = dir.mkdir(name);
    dir.mkdir(&format!("{name}/logs"));
    for file in [
        "state.json",
        "notes.txt",
        "logs/bridge.log.1",
        "logs/other.log",
    ] {
        let path = folder.join(file);
        std::fs::write(&path, "x").unwrap();
        set_mode(&path, 0o644);
    }
    set_mode(&folder.join("logs"), 0o755);
    // The set-group bit is not the bridge's to take.
    set_mode(&folder, 0o2755);
    folder
}

fn modes(folder: &Path) -> [u32; 4] {
    [
        "state.json",
        "notes.txt",
        "logs/bridge.log.1",
        "logs/other.log",
    ]
    .map(|file| mode(&folder.join(file)))
}

#[test]
fn a_start_closes_its_own_folder_and_its_own_files() {
    let dir = TestDir::new();
    let folder = open_folder(&dir, "push-messenger/agents/one");
    let home = dir.path().join("push-messenger");
    private::close(&folder, &home).unwrap();
    let all = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o7777;
    assert_eq!((all, mode(&folder.join("logs"))), (0o2700, 0o700));
    assert_eq!(modes(&folder), [0o600, 0o644, 0o600, 0o644]);
}

#[test]
fn a_start_in_a_shared_folder_closes_its_own_files_alone() {
    let dir = TestDir::new();
    let folder = open_folder(&dir, "shared");
    let home = dir.path().join("push-messenger");
    let error = private::close(&folder, &home).unwrap_err();
    assert!(error.to_string().contains("other accounts"), "{error}");
    let folders = [mode(&folder), mode(&folder.join("logs"))];
    assert_eq!(folders, [0o755; 2]);
    assert_eq!(modes(&folder), [0o600, 0o644, 0o600, 0o644]);
    // The way there does not make it the bridge's own.
    let around = home.join("..").join("shared");
    std::fs::create_dir(&home).unwrap();
    private::close(&around, &home).unwrap_err();
    assert_eq!(mode(&folder), 0o755);
}

#[test]
fn rights_that_are_narrower_and_what_a_link_leads_to_stay() {
    let dir = TestDir::new();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "x").unwrap();
    set_mode(&outside, 0o644);
    let folder = dir.mkdir("home/bridge");
    std::os::unix::fs::symlink(&outside, folder.join("config.json")).unwrap();
    let own = folder.join("state.json");
    std::fs::write(&own, "x").unwrap();
    set_mode(&own, 0o400);
    private::close(&folder, &dir.path().join("home")).unwrap();
    assert_eq!((mode(&outside), mode(&own)), (0o644, 0o400));
    assert_eq!(mode(&folder), 0o700);
}

#[test]
fn a_whole_file_replaces_the_rights_of_the_old_one() {
    let dir = TestDir::new();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "old").unwrap();
    set_mode(&path, 0o666);
    whole_file::write(&path, b"new").unwrap();
    assert_eq!(mode(&path), 0o600);
}
