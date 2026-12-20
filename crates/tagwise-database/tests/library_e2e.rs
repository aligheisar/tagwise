//! End-to-end library service tests; the external fixture test is opt-in.
use std::{fs, path::Path, time::UNIX_EPOCH};
use tagwise_database::{LibraryService, open};

fn record_scan(service: &mut LibraryService<'_>, library: &str) -> Vec<String> {
    let root = service.get(library).unwrap().unwrap().root;
    let scan = service.scan(library).unwrap();
    assert!(scan.errors.is_empty(), "scan errors: {:?}", scan.errors);
    let mut paths = Vec::new();
    for (index, file) in scan.files.iter().enumerate() {
        let relative = file.path.strip_prefix(&root).unwrap();
        let nanos =
            i64::try_from(file.modified.duration_since(UNIX_EPOCH).unwrap().as_nanos()).unwrap();
        service
            .record_file(
                library,
                &format!("{library}-{index}"),
                relative,
                file.size,
                nanos,
            )
            .unwrap();
        paths.push(relative.to_str().unwrap().to_owned());
    }
    paths
}

#[test]
fn register_scan_persist_reopen_and_track_missing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("music");
    fs::create_dir_all(root.join("album")).unwrap();
    fs::write(root.join("album/first.mp3"), b"first").unwrap();
    fs::write(root.join("album/second.FLAC"), b"second").unwrap();
    fs::write(root.join("album/notes.txt"), b"ignored").unwrap();
    let database = temp.path().join("library.sqlite");
    {
        let mut connection = open(&database).unwrap();
        let mut service = LibraryService::new(&mut connection);
        service
            .register("music", "Music", &root, "2026-01-01")
            .unwrap();
        service.select("music").unwrap();
        assert_eq!(
            record_scan(&mut service, "music"),
            ["album/first.mp3", "album/second.FLAC"]
        );
    }
    fs::remove_file(root.join("album/first.mp3")).unwrap();
    {
        let mut connection = open(&database).unwrap();
        let mut service = LibraryService::new(&mut connection);
        assert_eq!(service.selected().unwrap().unwrap().id, "music");
        let scan = service.scan("music").unwrap();
        assert!(scan.errors.is_empty());
        assert_eq!(scan.files.len(), 1);
        assert!(service.mark_missing("music", "music-0").unwrap());
        assert!(service.remove("music").unwrap());
        assert!(service.selected().unwrap().is_none());
        service
            .register("music", "Restored", &root, "later")
            .unwrap();
        assert!(service.get("music").unwrap().is_some());
        let rows: Vec<(String, i64, i64)> = connection
            .prepare("SELECT path,size,missing FROM files ORDER BY path")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                ("album/first.mp3".into(), 5, 1),
                ("album/second.FLAC".into(), 6, 0)
            ]
        );
    }
}

/// Run explicitly with TAGWISE_E2E_LIBRARY pointing to an existing music tree.
#[test]
#[ignore = "requires TAGWISE_E2E_LIBRARY pointing to a real music library"]
fn real_library_discovery_and_persistence() {
    let root = std::env::var_os("TAGWISE_E2E_LIBRARY").expect("set TAGWISE_E2E_LIBRARY");
    let root = fs::canonicalize(Path::new(&root)).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("library.sqlite");
    let count;
    {
        let mut connection = open(&database).unwrap();
        let mut service = LibraryService::new(&mut connection);
        service
            .register("real", "Real library", &root, "2026-01-01")
            .unwrap();
        service.select("real").unwrap();
        let paths = record_scan(&mut service, "real");
        assert!(
            !paths.is_empty(),
            "fixture must contain supported audio candidates"
        );
        count = paths.len();
        eprintln!("Recorded {count} audio candidates from {}", root.display());
    }
    let mut connection = open(&database).unwrap();
    assert_eq!(
        LibraryService::new(&mut connection)
            .selected()
            .unwrap()
            .unwrap()
            .root,
        root.to_str().unwrap()
    );
    let stored: i64 = connection
        .query_row(
            "SELECT count(*) FROM files WHERE library_id='real' AND missing=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(usize::try_from(stored).unwrap(), count);
}

#[test]
fn opening_a_removed_folder_restores_its_original_library() {
    let root = tempfile::tempdir().unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    let mut service = LibraryService::new(&mut conn);
    let original = service
        .register("original", "My music", root.path(), "2026-01-01")
        .unwrap();
    assert!(service.remove(&original.id).unwrap());
    assert_eq!(
        service.open_folder(&root.path().join(".")).unwrap(),
        original
    );
    assert_eq!(service.selected().unwrap(), Some(original.clone()));
    assert_eq!(service.list().unwrap(), [original]);
}
