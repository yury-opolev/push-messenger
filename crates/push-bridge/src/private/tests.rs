//! The rights of the bridge's folder and files on Unix.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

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
fn a_write_closes_a_folder_and_a_file_that_others_could_read() {
    let dir = TestDir::new();
    let folder = dir.mkdir("bridge");
    let path = folder.join("state.json");
    std::fs::write(&path, "{}").unwrap();
    set_mode(&path, 0o644);
    set_mode(&folder, 0o755);
    save(&StateFile::load(&path).unwrap());
    assert_eq!((mode(&folder), mode(&path)), (0o700, 0o600));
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

#[test]
fn rights_that_are_narrower_and_what_a_link_leads_to_stay() {
    let dir = TestDir::new();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "x").unwrap();
    set_mode(&outside, 0o644);
    let folder = dir.mkdir("bridge");
    std::os::unix::fs::symlink(&outside, folder.join("link")).unwrap();
    let own = folder.join("own");
    std::fs::write(&own, "x").unwrap();
    set_mode(&own, 0o400);
    private::close_folder(&folder).unwrap();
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

#[test]
fn a_folder_that_cannot_be_read_is_an_error() {
    let dir = TestDir::new();
    assert!(private::close_folder(&dir.path().join("missing")).is_err());
}
