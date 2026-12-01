//! How a save treats the destination file: read-only originals are refused,
//! permissions and Windows hidden/system flags survive, and saving through a
//! symbolic link updates the link's target instead of replacing the link.

use filecrew::DoOpts;
use filecrew::pkg::atomic_write;
use std::path::{Path, PathBuf};

const DOCX: &str = "tests/fixtures/report.docx";
const EDIT: &str = "replace p2 'Saved by a test'";

fn opts() -> DoOpts {
    DoOpts { dry: false, out: None }
}

fn fixture_copy() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("report.docx");
    std::fs::copy(DOCX, &dest).unwrap();
    (dir, dest)
}

fn no_temp_files(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".filecrew-"))
        .collect();
    assert!(left.is_empty(), "temp files left behind: {left:?}");
}

fn set_readonly(path: &Path, on: bool) {
    let mut p = std::fs::metadata(path).unwrap().permissions();
    p.set_readonly(on);
    std::fs::set_permissions(path, p).unwrap();
}

#[test]
fn read_only_original_is_refused_and_unchanged() {
    let (dir, path) = fixture_copy();
    let before = std::fs::read(&path).unwrap();
    set_readonly(&path, true);
    let err = filecrew::run_do(&path, EDIT, &opts()).unwrap_err();
    let text = format!("{err:#}");
    set_readonly(&path, false);
    assert_eq!(
        text,
        format!("{} is read-only; clear it or save to another path. The original is unchanged.", path.display())
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "a read-only file was changed");
    no_temp_files(dir.path());
    // Once cleared, the same edit goes through.
    filecrew::run_do(&path, EDIT, &opts()).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn read_only_original_can_be_saved_to_another_path() {
    let (dir, path) = fixture_copy();
    let before = std::fs::read(&path).unwrap();
    set_readonly(&path, true);
    let out = dir.path().join("copy.docx");
    let r = filecrew::run_do(&path, EDIT, &DoOpts { dry: false, out: Some(out.clone()) });
    set_readonly(&path, false);
    r.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_ne!(std::fs::read(&out).unwrap(), before);
}

#[test]
fn new_file_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("fresh.bin");
    atomic_write(&dest, b"hello").unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    no_temp_files(dir.path());
}

#[cfg(unix)]
#[test]
fn unix_mode_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, path) = fixture_copy();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    filecrew::run_do(&path, EDIT, &opts()).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o640);
    no_temp_files(dir.path());
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::Write;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;

    /// A copy of the fixture created with the given attributes.
    fn attributed_copy(attrs: u32) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("report.docx");
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).attributes(attrs).open(&dest).unwrap();
        f.write_all(&std::fs::read(DOCX).unwrap()).unwrap();
        drop(f);
        (dir, dest)
    }

    fn attrs(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().file_attributes()
    }

    #[test]
    fn hidden_file_stays_hidden() {
        let (dir, path) = attributed_copy(HIDDEN);
        assert_eq!(attrs(&path) & (HIDDEN | SYSTEM), HIDDEN);
        let before = std::fs::read(&path).unwrap();
        filecrew::run_do(&path, EDIT, &opts()).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), before, "the save did not land");
        assert_eq!(attrs(&path) & (HIDDEN | SYSTEM), HIDDEN, "attributes after save: {:#x}", attrs(&path));
        no_temp_files(dir.path());
    }

    #[test]
    fn hidden_system_file_stays_hidden_and_system() {
        let (dir, path) = attributed_copy(HIDDEN | SYSTEM);
        let before = std::fs::read(&path).unwrap();
        filecrew::run_do(&path, EDIT, &opts()).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), before);
        assert_eq!(attrs(&path) & (HIDDEN | SYSTEM), HIDDEN | SYSTEM, "attributes after save: {:#x}", attrs(&path));
        no_temp_files(dir.path());
    }

    #[test]
    fn plain_file_does_not_become_hidden() {
        let (dir, path) = fixture_copy();
        filecrew::run_do(&path, EDIT, &opts()).unwrap();
        assert_eq!(attrs(&path) & (HIDDEN | SYSTEM), 0);
        no_temp_files(dir.path());
    }
}

// ---------- symbolic links ----------

#[cfg(unix)]
fn symlink(to: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(to, link)
}

#[cfg(windows)]
fn symlink(to: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(to, link)
}

/// Make a symlink, or say why the test is skipped (on Windows this needs
/// Developer Mode or an elevated shell).
fn try_symlink(to: &Path, link: &Path) -> bool {
    match symlink(to, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skipped: can't create a symlink here ({e})");
            false
        }
    }
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).unwrap().file_type().is_symlink()
}

#[test]
fn saving_through_a_symlink_keeps_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.docx");
    std::fs::copy(DOCX, &real).unwrap();
    let link = dir.path().join("link.docx");
    if !try_symlink(&real, &link) {
        return;
    }
    let before = std::fs::read(&real).unwrap();
    let r = filecrew::run_do(&link, EDIT, &opts()).unwrap();
    assert!(r.ends_with("saved link.docx"), "{r}");
    assert!(is_link(&link), "the link was replaced by a regular file");
    assert_eq!(std::fs::read_link(&link).unwrap(), real);
    let after = std::fs::read(&real).unwrap();
    assert_ne!(after, before, "the target was not updated");
    assert_eq!(std::fs::read(&link).unwrap(), after);
    no_temp_files(dir.path());
}

#[test]
fn relative_links_resolve_against_the_links_folder() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let real = dir.path().join("real.docx");
    std::fs::copy(DOCX, &real).unwrap();
    // sub/a.docx -> ../real.docx, and b.docx -> sub/a.docx (a two-link chain).
    let a = sub.join("a.docx");
    let b = dir.path().join("b.docx");
    if !try_symlink(Path::new("../real.docx"), &a) {
        return;
    }
    assert!(try_symlink(Path::new("sub/a.docx"), &b));
    let before = std::fs::read(&real).unwrap();
    filecrew::run_do(&b, EDIT, &opts()).unwrap();
    assert!(is_link(&a) && is_link(&b), "a link was replaced by a regular file");
    assert_eq!(std::fs::read_link(&a).unwrap(), Path::new("../real.docx"));
    assert_eq!(std::fs::read_link(&b).unwrap(), Path::new("sub/a.docx"));
    assert_ne!(std::fs::read(&real).unwrap(), before);
    no_temp_files(dir.path());
    no_temp_files(&sub);
}

#[test]
fn a_link_to_a_missing_file_creates_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("later.bin");
    let link = dir.path().join("link.bin");
    if !try_symlink(&real, &link) {
        return;
    }
    atomic_write(&link, b"hello").unwrap();
    assert!(is_link(&link));
    assert_eq!(std::fs::read(&real).unwrap(), b"hello");
}

#[test]
fn a_link_loop_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.bin"), dir.path().join("b.bin"));
    if !try_symlink(Path::new("b.bin"), &a) {
        return;
    }
    assert!(try_symlink(Path::new("a.bin"), &b));
    let err = atomic_write(&a, b"x").unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("loops") && text.contains("The original is unchanged."), "{text}");
    assert!(is_link(&a) && is_link(&b));
    no_temp_files(dir.path());
}

#[test]
fn a_read_only_target_behind_a_link_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.docx");
    std::fs::copy(DOCX, &real).unwrap();
    let link = dir.path().join("link.docx");
    if !try_symlink(&real, &link) {
        return;
    }
    let before = std::fs::read(&real).unwrap();
    set_readonly(&real, true);
    let err = filecrew::run_do(&link, EDIT, &opts()).unwrap_err();
    set_readonly(&real, false);
    assert!(format!("{err:#}").contains("is read-only; clear it or save to another path."), "{err:#}");
    assert!(is_link(&link));
    assert_eq!(std::fs::read(&real).unwrap(), before);
}
