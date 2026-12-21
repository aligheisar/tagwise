#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tagwise_producer_manager::{Error, ExecutableProducer};
use tagwise_plugin_protocol::{Arguments, Error as ProtocolError};

fn script(dir: &Path, body: &str) -> PathBuf {
    let file = tempfile::NamedTempFile::new_in(dir).unwrap();
    let (handle, path) = file.keep().unwrap();
    drop(handle);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[test]
fn process_rejects_bad_json_wrong_version_and_excess_output() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        ExecutableProducer::load(&script(dir.path(), "printf garbage")),
        Err(Error::Protocol(ProtocolError::Json(_)))
    ));
    assert!(matches!(
        ExecutableProducer::load(&script(
            dir.path(),
            r#"printf '%s' '{"protocol_version":9,"payload":null}'"#
        )),
        Err(Error::Protocol(ProtocolError::Version { found: 9 }))
    ));
    for (command, stream) in [
        ("head -c 9000000 /dev/zero", "stdout"),
        ("head -c 70000 /dev/zero >&2", "stderr"),
    ] {
        assert!(
            matches!(ExecutableProducer::load(&script(dir.path(), command)),
            Err(Error::Protocol(ProtocolError::Limit { stream: found, .. })) if found == stream)
        );
    }
    assert!(
        matches!(ExecutableProducer::load(&script(dir.path(), "echo failed >&2; exit 3")),
        Err(Error::Exit { stderr, .. }) if stderr.trim() == "failed")
    );
}

#[test]
fn hung_process_is_timed_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = script(dir.path(), "exec sleep 30");
    assert!(matches!(
        ExecutableProducer::load_with_timeout(&path, Duration::from_millis(100)),
        Err(Error::Timeout(_))
    ));
}

#[test]
fn unknown_targets_and_invalid_operations_fail_before_review() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("music");
    fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    fs::write(root.join("song.mp3"), audio).unwrap();
    fs::write(root.join("other.mp3"), audio).unwrap();
    let mut conn = tagwise_database::open(dir.path().join("library.sqlite")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Music", &root, "now")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "lib", &tagwise_metadata::LoftyMetadata, |_| {})
        .unwrap();
    let file = tagwise_database::indexed_files(&conn, "lib")
        .unwrap()
        .into_iter()
        .find(|file| file.path == "song.mp3")
        .unwrap();
    for (id, destination) in [
        ("unknown", "new.mp3"),
        (&file.id, "../escape.mp3"),
        (&file.id, "other.mp3"),
    ] {
        let path = script(
            dir.path(),
            &format!(
                r#"
case "$(cat)" in
  *'"type":"describe"'*) printf '%s' '{{"protocol_version":1,"payload":{{"type":"metadata","metadata":{{"id":"p","name":"p","title":"P","description":"","version":"1","tags":[],"arguments":[]}}}}}}' ;;
  *) printf '%s' '{{"protocol_version":1,"payload":{{"type":"output","output":{{"diagnostics":[],"proposals":[{{"target":{{"type":"file","id":"{id}"}},"kind":{{"type":"rename_file","destination":"{destination}"}}}}]}}}}}}' ;;
esac
"#
            ),
        );
        let producer = ExecutableProducer::load(&path).unwrap();
        let error = producer
            .run(&mut conn, "lib", "batch", Arguments::new())
            .err()
            .unwrap();
        if id == "unknown" {
            assert!(matches!(error, Error::Proposal(_)));
        } else {
            assert!(matches!(error, Error::Operation { .. }), "{error}");
        }
        assert_eq!(fs::read(root.join("song.mp3")).unwrap(), audio);
        assert!(!dir.path().join("escape.mp3").exists());
    }
}
