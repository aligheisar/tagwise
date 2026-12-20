use std::fs;
use tagwise_core::{ExecutionStatus, Operation, OperationKind, ReviewStatus};
use tagwise_operations::{ValidationError, capture_state, validate};
use tempfile::tempdir;

fn proposal(root: &std::path::Path, target: &str, kind: OperationKind) -> Operation {
    Operation {
        id: "op".into(),
        library_id: "library".into(),
        target: target.into(),
        file_id: None,
        producer_id: "producer".into(),
        kind,
        expected: capture_state(&root.join(target), true).unwrap(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    }
}

#[test]
fn detects_changed_and_missing_sources_and_destination_collisions() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("source.mp3"), b"original").unwrap();
    let op = proposal(
        root,
        "source.mp3",
        OperationKind::MoveFile {
            destination: "dest.mp3".into(),
        },
    );
    assert!(validate(root, "library", &op).is_ok());
    fs::write(root.join("dest.mp3"), b"existing").unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
    fs::remove_file(root.join("dest.mp3")).unwrap();
    fs::write(root.join("source.mp3"), b"changed!").unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
    fs::remove_file(root.join("source.mp3")).unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
}

#[test]
fn rejects_unsafe_paths_and_wrong_library() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("source.mp3"), b"original").unwrap();
    let mut op = proposal(
        root,
        "source.mp3",
        OperationKind::MoveFile {
            destination: "../outside.mp3".into(),
        },
    );
    assert!(validate(root, "library", &op).is_err());
    op.kind = OperationKind::MoveFile {
        destination: "other.mp3".into(),
    };
    assert!(validate(root, "other-library", &op).is_err());
    op.target = "../source.mp3".into();
    assert!(validate(root, "library", &op).is_err());
}

#[cfg(unix)]
#[test]
fn rejects_symlink_components() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    fs::write(dir.path().join("source.mp3"), b"original").unwrap();
    symlink(outside.path(), dir.path().join("link")).unwrap();
    let op = proposal(
        dir.path(),
        "source.mp3",
        OperationKind::MoveFile {
            destination: "link/out.mp3".into(),
        },
    );
    assert!(validate(dir.path(), "library", &op).is_err());
}

#[test]
fn directory_conflicts_when_a_nested_file_changes() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("album/sub")).unwrap();
    fs::write(root.join("album/sub/song.mp3"), b"original").unwrap();
    let op = Operation {
        id: "dir".into(),
        library_id: "library".into(),
        target: "album".into(),
        file_id: None,
        producer_id: "producer".into(),
        kind: OperationKind::RenameDirectory {
            destination: "renamed".into(),
        },
        expected: capture_state(&root.join("album"), true).unwrap(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    };
    assert!(validate(root, "library", &op).is_ok());
    fs::write(root.join("album/sub/song.mp3"), b"modified").unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
}

#[cfg(unix)]
#[test]
fn directory_state_rejects_nested_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("album")).unwrap();
    symlink("/tmp", dir.path().join("album/link")).unwrap();
    assert!(capture_state(&dir.path().join("album"), true).is_err());
}

#[test]
fn file_proposals_require_a_content_hash() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("source.mp3"), b"content").unwrap();
    let mut op = proposal(
        dir.path(),
        "source.mp3",
        OperationKind::RenameFile {
            destination: "new.mp3".into(),
        },
    );
    op.expected.content_hash = None;
    assert!(matches!(
        validate(dir.path(), "library", &op),
        Err(ValidationError::Invalid(_))
    ));
}

#[test]
fn rejects_direct_access_to_reserved_staging_paths() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("source.mp3"), b"content").unwrap();
    let mut op = proposal(
        dir.path(),
        "source.mp3",
        OperationKind::MoveFile {
            destination: ".tagwise-hidden/replacement".into(),
        },
    );
    assert!(matches!(
        validate(dir.path(), "library", &op),
        Err(ValidationError::Invalid(_))
    ));
    op.target = ".tagwise-hidden/replacement".into();
    op.kind = OperationKind::MoveFile {
        destination: "other.mp3".into(),
    };
    assert!(matches!(
        validate(dir.path(), "library", &op),
        Err(ValidationError::Invalid(_))
    ));
}

#[cfg(unix)]
#[test]
fn rejects_a_registered_root_replaced_by_a_symlink() {
    use std::os::unix::fs::symlink;
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("library");
    let other = tmp.path().join("other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(root.join("source.mp3"), b"content").unwrap();
    fs::write(other.join("source.mp3"), b"content").unwrap();
    let op = proposal(
        &root,
        "source.mp3",
        OperationKind::RenameFile {
            destination: "renamed.mp3".into(),
        },
    );
    fs::rename(&root, tmp.path().join("old-library")).unwrap();
    symlink(&other, &root).unwrap();
    assert!(validate(&root, "library", &op).is_err());
    assert!(other.join("source.mp3").exists());
}

#[cfg(unix)]
#[test]
fn symlink_substitutions_are_conflicts() {
    use std::os::unix::fs::symlink;
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("source"), b"content").unwrap();
    let op = proposal(
        root,
        "source",
        OperationKind::RenameFile {
            destination: "dest".into(),
        },
    );
    fs::remove_file(root.join("source")).unwrap();
    symlink("/etc/passwd", root.join("source")).unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
    fs::remove_file(root.join("source")).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let op = proposal(
        root,
        "source",
        OperationKind::RenameFile {
            destination: "dest".into(),
        },
    );
    symlink("/etc/passwd", root.join("dest")).unwrap();
    assert!(matches!(
        validate(root, "library", &op),
        Err(ValidationError::Conflict(_))
    ));
}
