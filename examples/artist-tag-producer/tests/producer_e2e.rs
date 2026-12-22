#![cfg(target_os = "linux")]

use std::{fs, path::PathBuf};
use tagwise_core::{BatchStatus, ReviewStatus};
use tagwise_producer_manager::{Error, ProducerConfig, ProducerManager};
use tagwise_sdk::{ArgumentValue, Arguments};

#[test]
fn indexed_audio_flows_through_the_sdk_to_review_and_execution() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("music");
    fs::create_dir(&root).unwrap();
    let path = root.join("song.mp3");
    let audio = include_bytes!("../../../crates/tagwise-metadata/tests/fixtures/silence.mp3");
    fs::write(&path, audio).unwrap();
    let mut conn = tagwise_database::open(dir.path().join("library.sqlite")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Music", &root, "now")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "lib", &tagwise_metadata::LoftyMetadata, |_| {})
        .unwrap();
    let manager = ProducerManager {
        installed: dir.path().join("plugins"),
        built_in: vec![],
        builds: dir.path().join("builds"),
        cargo: "cargo".into(),
    };
    let project = manager.installed.join("artist-tag");
    fs::create_dir_all(project.join("src")).unwrap();
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../crates/tagwise-sdk");
    fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"
[package]
name = "artist-tag-example"
version = "0.1.0"
edition = "2024"
[dependencies]
tagwise-sdk = {{ path = {:?} }}
"#,
            sdk
        ),
    )
    .unwrap();
    fs::write(project.join("src/main.rs"), include_str!("../src/main.rs")).unwrap();
    let registry = manager.refresh(&conn);
    let id = "example.artist-tag";
    let producer = registry.producers.get(id).unwrap_or_else(|| {
        panic!(
            "{:?}",
            registry
                .diagnostics
                .iter()
                .map(|d| &d.message)
                .collect::<Vec<_>>()
        )
    });
    assert!(matches!(
        producer.run(&mut conn, "lib", "batch", Arguments::new()),
        Err(Error::Protocol(_))
    ));
    let arguments: Arguments = [(
        "artist".into(),
        ArgumentValue::String("Example Artist".into()),
    )]
    .into();
    registry
        .configure(
            &mut conn,
            id,
            ProducerConfig {
                enabled: true,
                arguments,
            },
        )
        .unwrap();
    let mut batch = registry.run(&mut conn, id, "lib", "batch").unwrap().batch;
    assert_eq!(batch.operations.len(), 1);
    assert_eq!(batch.operations[0].target, "song.mp3");
    assert_eq!(batch.operations[0].review, ReviewStatus::Pending);
    assert_eq!(fs::read(&path).unwrap(), audio);
    batch.operations[0].review = ReviewStatus::Accepted;
    tagwise_operations::execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.status, BatchStatus::Applied);
    assert_eq!(
        tagwise_metadata::read_common_tags(&path).unwrap()["artist"],
        ["Example Artist"]
    );
    assert!(
        registry
            .run(&mut conn, id, "lib", "next")
            .unwrap()
            .batch
            .operations
            .is_empty()
    );
    fs::remove_dir_all(&project).unwrap();
    assert!(!manager.refresh(&conn).producers.contains_key(id));
    let history = tagwise_database::operation_store::load(&conn, "batch")
        .unwrap()
        .unwrap();
    assert_eq!(history.status, BatchStatus::Applied);
    assert_eq!(history.operations[0].producer_id, id);
}
