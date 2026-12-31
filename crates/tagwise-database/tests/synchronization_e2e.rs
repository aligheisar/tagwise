use tagwise_database::{LibraryService, SyncEvent, synchronize};
use tagwise_metadata::LoftyMetadata;

#[test]
fn indexes_readable_files_and_retries_failed_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite");
    let music = dir.path().join("music");
    std::fs::create_dir(&music).unwrap();
    let fixture = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::write(music.join("a.mp3"), fixture).unwrap();
    let mut conn = tagwise_database::open(&db).unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", &music, "now")
        .unwrap();
    let mut events = Vec::new();
    synchronize(&mut conn, "one", &LoftyMetadata, |e| events.push(e)).unwrap();
    assert!(matches!(
        events.last(),
        Some(SyncEvent::Finished { indexed: 1, .. })
    ));
    events.clear();
    synchronize(&mut conn, "one", &LoftyMetadata, |e| events.push(e)).unwrap();
    assert!(matches!(
        events.last(),
        Some(SyncEvent::Finished { unchanged: 1, .. })
    ));
    std::fs::write(music.join("bad.mp3"), b"not audio").unwrap();
    std::fs::write(
        music.join("new.flac"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.flac"),
    )
    .unwrap();
    std::fs::remove_file(music.join("a.mp3")).unwrap();
    events.clear();
    tagwise_database::synchronize_cancellable(
        &mut conn,
        "one",
        &LoftyMetadata,
        4,
        || false,
        |e| events.push(e),
    )
    .unwrap();
    assert!(
        matches!(
            events.last(),
            Some(SyncEvent::Finished {
                indexed: 1,
                unchanged: 0,
                missing: 1,
                failed: 1
            })
        ),
        "{events:?}"
    );
    assert!(matches!(
        events.as_slice(),
        [.., SyncEvent::Processed(2), SyncEvent::Finished { .. }]
    ));
    drop(conn);

    let mut conn = tagwise_database::open(&db).unwrap();
    let overview = tagwise_database::overview_file_summaries(&conn, "one").unwrap();
    assert_eq!(overview.len(), 3);
    assert!(overview[0].0.missing);
    let failed = &overview[1].0;
    assert_eq!(failed.path, "bad.mp3");
    assert!(!failed.missing);
    assert!(failed.scan_error.as_deref().unwrap().contains("parse"));
    assert!(failed.metadata.tags.is_empty());
    assert!(failed.state.content_hash.is_none());
    assert_eq!(
        tagwise_database::indexed_files_for_tags(&conn, "one")
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        tagwise_database::indexed_files(&conn, "one").unwrap().len(),
        2
    );

    std::fs::write(music.join("bad.mp3"), fixture).unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let recovered = tagwise_database::overview_file_summaries(&conn, "one").unwrap();
    assert_eq!(recovered[1].0.id, failed.id);
    assert!(recovered[1].0.scan_error.is_none());
    assert!(recovered[1].0.state.content_hash.is_some());

    // A previously indexed file must lose its usable snapshot if a later scan fails.
    std::fs::write(music.join("bad.mp3"), b"not audio again").unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let overview = tagwise_database::overview_file_summaries(&conn, "one").unwrap();
    assert_eq!(overview[1].0.id, failed.id);
    assert!(overview[1].0.state.content_hash.is_none());
    assert_eq!(
        tagwise_database::indexed_files_for_tags(&conn, "one")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn changed_files_and_libraries_are_isolated_and_history_is_retained() {
    use tagwise_metadata::{MetadataEdit, MetadataStore, TagEdit};
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let original = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::write(a.join("song.mp3"), original).unwrap();
    std::fs::write(b.join("song.mp3"), original).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    for (id, root) in [("a", &a), ("b", &b)] {
        LibraryService::new(&mut conn)
            .register(id, id, root, "now")
            .unwrap();
        synchronize(&mut conn, id, &LoftyMetadata, |_| {}).unwrap();
    }
    let a_before = tagwise_database::indexed_files(&conn, "a")
        .unwrap()
        .remove(0);
    let b_before = tagwise_database::indexed_files(&conn, "b")
        .unwrap()
        .remove(0);
    assert_ne!(a_before.id, b_before.id);
    assert!(
        a_before
            .state
            .content_hash
            .as_deref()
            .unwrap()
            .starts_with("sha256:")
    );
    conn.execute("INSERT INTO operation_batches(id,library_id,state,created_at) VALUES ('batch','a','done','now')", []).unwrap();
    conn.execute("INSERT INTO operations(id,batch_id,file_id,operation_json,review_status,execution_status) VALUES ('op','batch',?1,'{}','accepted','done')", [&a_before.id]).unwrap();
    let edited = a.join("new.mp3");
    LoftyMetadata
        .write_copy(
            &a.join("song.mp3"),
            &edited,
            &MetadataEdit {
                tags: vec![TagEdit::Set {
                    field: "title".into(),
                    values: vec!["Changed".into()],
                }],
                ..Default::default()
            },
        )
        .unwrap();
    std::fs::rename(edited, a.join("song.mp3")).unwrap();
    synchronize(&mut conn, "a", &LoftyMetadata, |_| {}).unwrap();
    let changed = tagwise_database::indexed_files(&conn, "a")
        .unwrap()
        .remove(0);
    assert_eq!(changed.id, a_before.id);
    assert_eq!(changed.metadata.tags["title"], ["Changed"]);
    assert_ne!(changed.state.content_hash, a_before.state.content_hash);
    assert_eq!(
        tagwise_database::indexed_files(&conn, "b").unwrap(),
        vec![b_before]
    );
    std::fs::remove_file(a.join("song.mp3")).unwrap();
    synchronize(&mut conn, "a", &LoftyMetadata, |_| {}).unwrap();
    assert!(tagwise_database::indexed_files(&conn, "a").unwrap()[0].missing);
    let history_file: String = conn
        .query_row("SELECT file_id FROM operations WHERE id='op'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(history_file, a_before.id);
    assert!(!tagwise_database::indexed_files(&conn, "b").unwrap()[0].missing);
}

#[test]
fn interrupted_transaction_rolls_back_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let fixture = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::write(tmp.path().join("a.mp3"), fixture).unwrap();
    std::fs::write(tmp.path().join("b.mp3"), fixture).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("a", "A", tmp.path(), "now")
        .unwrap();
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        synchronize(&mut conn, "a", &LoftyMetadata, |event| {
            if let SyncEvent::Reading(path) = event
                && path.ends_with("b.mp3")
            {
                panic!("interrupted");
            }
        })
        .unwrap();
    }));
    assert!(interrupted.is_err());
    assert!(
        tagwise_database::indexed_files(&conn, "a")
            .unwrap()
            .is_empty()
    );
    synchronize(&mut conn, "a", &LoftyMetadata, |_| {}).unwrap();
    assert_eq!(
        tagwise_database::indexed_files(&conn, "a").unwrap().len(),
        2
    );
}

#[test]
#[ignore = "requires TAGWISE_E2E_LIBRARY pointing to a real music library"]
fn real_library_synchronization() {
    let root = std::env::var_os("TAGWISE_E2E_LIBRARY").expect("set TAGWISE_E2E_LIBRARY");
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("index.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    LibraryService::new(&mut conn)
        .register("real", "Real", std::path::Path::new(&root), "now")
        .unwrap();
    let start = std::time::Instant::now();
    tagwise_database::synchronize_library(&mut conn, "real", 64, false, || false, |_| {}).unwrap();
    let initial_scan = start.elapsed();
    let files = tagwise_database::overview_file_summaries(&conn, "real").unwrap();
    let indexed = files
        .iter()
        .filter(|(file, _)| file.scan_error.is_none())
        .count();
    assert!(indexed > 0);
    let mut events = Vec::new();
    let start = std::time::Instant::now();
    tagwise_database::synchronize_library(
        &mut conn,
        "real",
        64,
        false,
        || false,
        |e| events.push(e),
    )
    .unwrap();
    let rescan = start.elapsed();
    assert!(matches!(
        events.last(),
        Some(SyncEvent::Finished { indexed: 0, unchanged, .. }) if *unchanged == indexed
    ));
    drop(conn);
    let bytes = std::fs::metadata(&db).unwrap().len();
    let conn = tagwise_database::open(db).unwrap();
    assert_eq!(
        tagwise_database::overview_file_summaries(&conn, "real").unwrap(),
        files
    );
    eprintln!(
        "Indexed {indexed}/{} files in {initial_scan:.2?}, rescanned in {rescan:.2?}, index {bytes} bytes",
        files.len(),
    );
}

#[test]
fn migrates_version_two_and_populates_missing_hash() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("song.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("a", "A", tmp.path(), "now")
        .unwrap();
    synchronize(&mut conn, "a", &LoftyMetadata, |_| {}).unwrap();
    let id = tagwise_database::indexed_files(&conn, "a").unwrap()[0]
        .id
        .clone();
    conn.execute_batch("DROP TABLE file_content_hashes; PRAGMA user_version=2;")
        .unwrap();
    tagwise_database::migrate(&mut conn).unwrap();
    let old = tagwise_database::indexed_files(&conn, "a").unwrap();
    assert!(old[0].state.content_hash.is_none());
    synchronize(&mut conn, "a", &LoftyMetadata, |_| {}).unwrap();
    let new = tagwise_database::indexed_files(&conn, "a").unwrap();
    assert_eq!(new[0].id, id);
    assert!(new[0].state.content_hash.is_some());
}

#[test]
fn indexes_a_file_with_malformed_id3v1_year_without_modifying_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("malformed.mp3");
    let mut bytes = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3").to_vec();
    let mut tag = [0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    tag[93..97].copy_from_slice(b"bad!");
    bytes.extend_from_slice(&tag);
    std::fs::write(&path, &bytes).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", tmp.path(), "now")
        .unwrap();
    synchronize(&mut conn, "music", &LoftyMetadata, |_| {}).unwrap();
    assert_eq!(
        tagwise_database::indexed_files(&conn, "music")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn scan_adopts_replaced_library_root_and_retires_old_batches() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    std::fs::create_dir(&music).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::write(music.join("original.mp3"), audio).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", &music, "now")
        .unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let batch = tagwise_core::OperationBatch {
        id: "old".into(),
        library_id: "one".into(),
        status: tagwise_core::BatchStatus::Prepared,
        operations: vec![],
    };
    tagwise_database::operation_store::prepare(&mut conn, &batch, "now").unwrap();
    let before = tagwise_database::registered_root_identity(&conn, "one").unwrap();
    std::fs::rename(&music, dir.path().join("original")).unwrap();
    std::fs::create_dir(&music).unwrap();
    std::fs::write(music.join("replacement.mp3"), audio).unwrap();

    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    assert_ne!(
        before,
        tagwise_database::registered_root_identity(&conn, "one").unwrap()
    );
    assert!(
        tagwise_database::operation_store::prepared_batches(&conn, "one")
            .unwrap()
            .is_empty()
    );
    assert!(tagwise_database::operation_store::ensure_current_root(&conn, "old").is_err());
    assert_eq!(
        tagwise_database::operation_store::load(&conn, "old").unwrap(),
        Some(batch)
    );
    let files = tagwise_database::indexed_files(&conn, "one").unwrap();
    assert!(
        files
            .iter()
            .any(|file| file.path == "original.mp3" && file.missing)
    );
    assert!(
        files
            .iter()
            .any(|file| file.path == "replacement.mp3" && !file.missing)
    );
}

#[test]
fn rescan_keeps_the_file_id_of_a_manually_moved_track() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::create_dir(root.join("Album")).unwrap();
    std::fs::write(root.join("Album/track.mp3"), audio).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", root, "now")
        .unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let original = tagwise_database::indexed_files(&conn, "one")
        .unwrap()
        .remove(0);
    std::fs::rename(root.join("Album/track.mp3"), root.join("track.mp3")).unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let files = tagwise_database::indexed_files(&conn, "one").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, original.id);
    assert_eq!(files[0].path, "track.mp3");
    assert!(!files[0].missing);
}

#[test]
fn conditional_scan_reuses_the_index_and_restores_unchanged_returning_tracks() {
    use tagwise_database::{indexed_files, synchronize_if_stale};

    let dir = tempfile::tempdir().unwrap();
    let track = dir.path().join("track.mp3");
    let hidden = dir.path().join("track.offline");
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    std::fs::write(&track, audio).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", dir.path(), "now")
        .unwrap();
    synchronize(&mut conn, "one", &LoftyMetadata, |_| {}).unwrap();
    let original = indexed_files(&conn, "one").unwrap().remove(0);

    let mut events = Vec::new();
    let scan = |conn: &mut _, events: &mut Vec<_>| {
        events.clear();
        synchronize_if_stale(
            conn,
            "one",
            &LoftyMetadata,
            1,
            || false,
            |event| {
                events.push(event);
            },
        )
        .unwrap()
    };
    assert!(!scan(&mut conn, &mut events));
    assert!(matches!(events.as_slice(), [SyncEvent::Discovered(1)]));

    std::fs::rename(&track, &hidden).unwrap();
    assert!(scan(&mut conn, &mut events));
    assert!(indexed_files(&conn, "one").unwrap()[0].missing);

    std::fs::rename(&hidden, &track).unwrap();
    assert!(scan(&mut conn, &mut events));
    assert!(matches!(
        events.as_slice(),
        [
            SyncEvent::Discovered(1),
            SyncEvent::Processed(1),
            SyncEvent::Finished {
                indexed: 0,
                unchanged: 1,
                missing: 0,
                failed: 0,
            }
        ]
    ));
    let restored = indexed_files(&conn, "one").unwrap().remove(0);
    assert_eq!(restored.id, original.id);
    assert!(!restored.missing);
}

#[test]
fn rejects_content_changed_during_metadata_read_with_restored_mtime() {
    use std::{fs, path::Path};
    use tagwise_metadata::{ArtworkDetails, MetadataEdit, MetadataError, MetadataStore};

    struct ChangeOnRead;
    impl MetadataStore for ChangeOnRead {
        fn read(&self, path: &Path) -> Result<tagwise_core::MetadataSnapshot, MetadataError> {
            let snapshot = LoftyMetadata.read(path)?;
            let modified = fs::metadata(path)?.modified()?;
            let mut data = fs::read(path)?;
            data[0] ^= 1;
            fs::write(path, data)?;
            fs::File::open(path)?.set_modified(modified)?;
            Ok(snapshot)
        }

        fn read_artwork_details(&self, path: &Path) -> Result<Vec<ArtworkDetails>, MetadataError> {
            LoftyMetadata.read_artwork_details(path)
        }

        fn write_copy(
            &self,
            source: &Path,
            destination: &Path,
            edit: &MetadataEdit,
        ) -> Result<(), MetadataError> {
            LoftyMetadata.write_copy(source, destination, edit)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let track = dir.path().join("track.mp3");
    fs::write(
        &track,
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", dir.path(), "now")
        .unwrap();
    // Allow time to distinguish the creation and edit on filesystems with
    // subsecond timestamps coarser than the system clock.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let error = synchronize(&mut conn, "one", &ChangeOnRead, |_| {}).unwrap_err();
    assert!(error.to_string().contains("file changed during scan"));
    assert!(
        tagwise_database::indexed_files(&conn, "one")
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn compact_scan_counts_artwork_and_rejects_a_stale_deferred_hash() {
    use std::fs;
    use tagwise_core::Artwork;
    use tagwise_database::{
        materialize_content_hash, overview_file_summaries, synchronize_library,
    };
    use tagwise_metadata::{ArtworkEdit, MetadataEdit, MetadataStore};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("music");
    fs::create_dir(&root).unwrap();
    let source = dir.path().join("source.mp3");
    fs::write(
        &source,
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let track = root.join("track.mp3");
    LoftyMetadata
        .write_copy(
            &source,
            &track,
            &MetadataEdit {
                tags: Vec::new(),
                artwork: ArtworkEdit::Replace(Artwork {
                    mime_type: "image/jpeg".into(),
                    description: None,
                    data: include_bytes!("../../tagwise-metadata/tests/fixtures/cover.jpg")
                        .to_vec(),
                }),
            },
        )
        .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("one", "One", &root, "now")
        .unwrap();
    synchronize_library(&mut conn, "one", 4, false, || false, |_| {}).unwrap();
    let (original, covers) = overview_file_summaries(&conn, "one").unwrap().remove(0);
    assert_eq!(covers, 1);
    assert!(original.metadata.artwork.is_empty());
    let stored: String = conn
        .query_row("SELECT snapshot_json FROM file_metadata", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, "{}");
    assert!(original.state.content_hash.is_none());

    let modified = fs::metadata(&track).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let replacement = root.join("replacement");
    fs::copy(&track, &replacement).unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(replacement, &track).unwrap();
    synchronize_library(&mut conn, "one", 4, false, || false, |_| {}).unwrap();
    let (current, _) = overview_file_summaries(&conn, "one").unwrap().remove(0);
    assert_eq!(current.id, original.id);
    assert_eq!(
        current.state.modified_unix_nanos,
        original.state.modified_unix_nanos
    );
    assert!(
        materialize_content_hash(&conn, "one", &original.id, &original.path, &original.state)
            .is_err()
    );
    let current_request = (current.id.as_str(), current.path.as_str(), &current.state);
    let failed = tagwise_database::materialize_content_hashes(
        &conn,
        "one",
        &[
            current_request,
            (&original.id, &original.path, &original.state),
        ],
    );
    assert!(matches!(failed, Err((1, _))));
    assert!(
        overview_file_summaries(&conn, "one").unwrap()[0]
            .0
            .state
            .content_hash
            .is_none()
    );

    let hashes = tagwise_database::materialize_content_hashes(
        &conn,
        "one",
        &[current_request, current_request],
    )
    .unwrap();
    assert!(hashes.iter().all(|hash| hash.read_source));
    assert_eq!(hashes[0].digest, hashes[1].digest);
    let hash =
        materialize_content_hash(&conn, "one", &current.id, &current.path, &current.state).unwrap();
    assert!(hash.starts_with("sha256:"));
    assert_eq!(
        overview_file_summaries(&conn, "one").unwrap()[0]
            .0
            .state
            .content_hash,
        Some(hash)
    );
}
