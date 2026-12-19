use std::{fs, path::Path};
use tagwise_filesystem::{normalize_root, scan, validate_target};

#[test]
fn discovers_files_and_rejects_unsafe_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(root.join("nested/song.MP3"), b"audio").unwrap();
    fs::write(root.join("other.txt"), b"text").unwrap();
    let result = scan(root).unwrap();
    assert!(result.errors.is_empty());
    assert_eq!(result.files.len(), 1);
    assert_eq!(result.files[0].size, 5);
    assert_eq!(
        result.files[0].path,
        normalize_root(root).unwrap().join("nested/song.MP3")
    );
    for path in ["../escape", "/absolute", "", "nested/../../escape"] {
        assert!(validate_target(root, Path::new(path)).is_err(), "{path}");
    }
    assert!(validate_target(root, Path::new("nested/new.flac")).is_ok());
    assert!(scan(&root.join("absent")).is_err());
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    let outside = tmp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("song.mp3"), b"audio").unwrap();
    symlink(&outside, root.join("link")).unwrap();
    symlink(outside.join("song.mp3"), root.join("linked.mp3")).unwrap();
    assert!(scan(&root).unwrap().files.is_empty());
    assert!(validate_target(&root, Path::new("link/song.mp3")).is_err());
    assert!(validate_target(&root, Path::new("linked.mp3")).is_err());
}
