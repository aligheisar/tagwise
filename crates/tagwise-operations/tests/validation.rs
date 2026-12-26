use std::fs;
use tagwise_core::{
    BatchStatus, ExecutionStatus, Operation, OperationBatch, OperationKind, ReviewStatus,
};
use tagwise_operations::{ValidationError, capture_state, execute_batch, validate};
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
            remove_empty_source_folders: false,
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
            remove_empty_source_folders: false,
        },
    );
    assert!(validate(root, "library", &op).is_err());
    op.kind = OperationKind::MoveFile {
        destination: "other.mp3".into(),
        remove_empty_source_folders: false,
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
            remove_empty_source_folders: false,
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
            remove_empty_source_folders: false,
        },
    );
    assert!(matches!(
        validate(dir.path(), "library", &op),
        Err(ValidationError::Invalid(_))
    ));
    op.target = ".tagwise-hidden/replacement".into();
    op.kind = OperationKind::MoveFile {
        destination: "other.mp3".into(),
        remove_empty_source_folders: false,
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

#[test]
fn indexed_proposals_detect_changes_even_before_proposal_generation() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    use tagwise_operations::propose_indexed_file;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tagwise-metadata/tests/fixtures/silence.mp3"
    );
    fs::copy(fixture, root.join("a.mp3")).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let indexed = indexed_files(&conn, "lib").unwrap();
    let a = indexed.iter().find(|f| f.path == "a.mp3").unwrap();
    fs::write(root.join("a.mp3"), b"externally changed").unwrap();
    let mut first = propose_indexed_file(
        &conn,
        "lib",
        &a.id,
        "first",
        "producer",
        OperationKind::RenameFile {
            destination: "new-a.mp3".into(),
        },
    )
    .unwrap();
    assert_eq!(first.expected, a.state);
    assert_eq!(first.review, ReviewStatus::Pending);
    first.review = ReviewStatus::Accepted;
    assert!(matches!(
        validate(&root.canonicalize().unwrap(), "lib", &first),
        Err(ValidationError::Conflict(_))
    ));
}

#[test]
fn indexed_proposals_reject_missing_hashes_missing_files_and_unsafe_paths() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    use tagwise_operations::propose_indexed_file;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("a.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let id = indexed_files(&conn, "lib").unwrap()[0].id.clone();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::MoveFile {
                destination: "../escape".into(),
                remove_empty_source_folders: false,
            }
        )
        .is_err()
    );
    assert!(
        propose_indexed_file(
            &conn,
            "other",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
    conn.execute("UPDATE files SET missing=1 WHERE id=?1", [&id])
        .unwrap();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
    conn.execute("UPDATE files SET missing=0 WHERE id=?1", [&id])
        .unwrap();
    conn.execute("DELETE FROM file_content_hashes WHERE file_id=?1", [&id])
        .unwrap();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
}

#[test]
fn directory_proposal_captures_nested_state_at_generation() {
    use tagwise_operations::propose_directory;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(root.join("album/sub")).unwrap();
    fs::write(root.join("album/sub/song"), b"original").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = propose_directory(
        &mut conn,
        "lib",
        "album",
        "op",
        "producer",
        OperationKind::RenameDirectory {
            destination: "renamed".into(),
        },
    )
    .unwrap();
    assert_eq!(op.review, ReviewStatus::Pending);
    assert!(
        op.expected
            .content_hash
            .as_ref()
            .unwrap()
            .starts_with("sha256-tree-v2:")
    );
    fs::write(root.join("album/sub/song"), b"changed!").unwrap();
    op.review = ReviewStatus::Accepted;
    assert!(matches!(
        validate(&root.canonicalize().unwrap(), "lib", &op),
        Err(ValidationError::Conflict(_))
    ));
}

#[test]
fn removed_library_cannot_start_prepared_batch() {
    use tagwise_database::{LibraryService, operation_store};
    use tagwise_operations::execute_prepared_batch;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("library", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let op = proposal(
        &root,
        "source",
        OperationKind::RenameFile {
            destination: "new".into(),
        },
    );
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "library".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    LibraryService::new(&mut conn).remove("library").unwrap();
    assert!(execute_prepared_batch(&mut conn, &mut batch, "now").is_err());
    assert!(root.join("source").exists());
    assert!(!root.join("new").exists());
}

#[test]
fn file_move_reclaims_only_a_missing_index_entry_with_a_vacant_path() {
    for (missing, on_disk) in [(true, false), (true, true), (false, false)] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
        fs::write(root.join("source.mp3"), audio).unwrap();
        let mut op = proposal(
            root,
            "source.mp3",
            OperationKind::MoveFile {
                destination: "Artist/destination.mp3".into(),
                remove_empty_source_folders: false,
            },
        );
        let mut conn = tagwise_database::open_in_memory().unwrap();
        tagwise_database::LibraryService::new(&mut conn)
            .register("library", "Library", root, "now")
            .unwrap();
        conn.execute(
            "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
            [],
        )
        .unwrap();
        tagwise_database::synchronize(
            &mut conn,
            "library",
            &tagwise_metadata::LoftyMetadata,
            |_| {},
        )
        .unwrap();
        let source = tagwise_database::indexed_files(&conn, "library")
            .unwrap()
            .remove(0);
        op.file_id = Some(source.id.clone());
        conn.execute(
            "INSERT INTO files(id,library_id,path,size,missing) VALUES ('old','library','Artist/destination.mp3',0,?1)",
            [missing],
        )
        .unwrap();
        let mut batch = OperationBatch {
            id: "batch".into(),
            library_id: "library".into(),
            status: BatchStatus::Prepared,
            operations: vec![op],
        };
        tagwise_database::operation_store::prepare(&mut conn, &batch, "now").unwrap();
        if on_disk {
            fs::create_dir(root.join("Artist")).unwrap();
            fs::write(root.join("Artist/destination.mp3"), b"new file").unwrap();
        }
        tagwise_operations::execute_prepared_batch(&mut conn, &mut batch, "now").unwrap();
        let retired: Option<String> = conn
            .query_row(
                "SELECT (SELECT original_path FROM retired_file_paths WHERE file_id='old')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        if missing && !on_disk {
            assert_eq!(batch.operations[0].execution, ExecutionStatus::Applied);
            assert_eq!(retired.as_deref(), Some("Artist/destination.mp3"));
            assert!(!root.join("source.mp3").exists());
            assert_eq!(
                fs::read(root.join("Artist/destination.mp3")).unwrap(),
                audio
            );
            tagwise_database::synchronize(
                &mut conn,
                "library",
                &tagwise_metadata::LoftyMetadata,
                |_| {},
            )
            .unwrap();
            let indexed = tagwise_database::indexed_files(&conn, "library").unwrap();
            assert_eq!(indexed.len(), 1);
            assert_eq!(indexed[0].id, source.id);
            assert_eq!(indexed[0].path, "Artist/destination.mp3");
        } else {
            assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
            assert_eq!(retired, None);
            assert_eq!(fs::read(root.join("source.mp3")).unwrap(), audio);
            assert_eq!(
                fs::read(root.join("Artist/destination.mp3"))
                    .ok()
                    .as_deref(),
                on_disk.then_some(b"new file".as_slice())
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn registered_root_replaced_before_batch_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("library", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let op = proposal(
        &root,
        "source",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "library".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    fs::rename(&root, tmp.path().join("old-music")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let error = execute_batch(&mut conn, &mut batch, "now").unwrap_err();
    assert!(
        error.to_string().contains("library root identity changed"),
        "{error}"
    );
    assert_eq!(fs::read(root.join("source")).unwrap(), b"content");
    assert!(!root.join("renamed").exists());
    assert!(tmp.path().join("old-music/source").exists());
}

#[test]
fn interactive_preflight_still_requires_full_content_verification_at_approval() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    use tagwise_operations::{ProposalPreflight, validate_file_proposals, validate_review};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("audio.mp3");
    let mut audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3").to_vec();
    fs::write(&path, &audio).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", root.path(), "now")
        .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let indexed = indexed_files(&conn, "lib").unwrap();

    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let last = audio.last_mut().unwrap();
    *last ^= 1;
    fs::write(&path, &audio).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();

    let proposals = || {
        vec![(
            &indexed[0],
            "proposal".into(),
            OperationKind::RenameFile {
                destination: "renamed.mp3".into(),
            },
            None,
        )]
    };
    let pending = validate_file_proposals(
        &conn,
        "lib",
        "producer",
        ProposalPreflight::CheckFileAttributes,
        proposals(),
    )
    .unwrap();
    assert_eq!(pending[0].review, ReviewStatus::Pending);
    assert_eq!(pending[0].expected, indexed[0].state);
    assert!(matches!(
        validate_review(&conn, &pending[0]),
        Err(ValidationError::Conflict(_))
    ));
    assert!(
        validate_file_proposals(
            &conn,
            "lib",
            "producer",
            ProposalPreflight::VerifyContent,
            proposals(),
        )
        .is_err()
    );
}
