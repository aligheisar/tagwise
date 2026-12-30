#![cfg(target_os = "linux")]

use std::{fs, path::Path};
use tagwise_core::{BatchStatus, ReviewStatus};
use tagwise_producer_manager::{Error, ExecutableProducer, ProducerConfig, Registry};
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
    let producer =
        ExecutableProducer::load(Path::new(env!("CARGO_BIN_EXE_artist-tag-producer"))).unwrap();
    let id = "example.artist-tag";
    let metadata = producer.metadata();
    assert_eq!(metadata.id, id);
    conn.execute(
        "INSERT INTO producers (id, name, version) VALUES (?1, ?2, ?3)",
        [&metadata.id, &metadata.name, &metadata.version],
    )
    .unwrap();
    assert!(matches!(
        producer.run(&mut conn, "lib", "batch", Arguments::new()),
        Err(Error::Protocol(_))
    ));
    let arguments: Arguments = [(
        "artist".into(),
        ArgumentValue::String("Example Artist".into()),
    )]
    .into();
    let mut registry = Registry::default();
    registry.producers.insert(id.into(), producer);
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
    let history = tagwise_database::operation_store::load(&conn, "batch")
        .unwrap()
        .unwrap();
    assert_eq!(history.status, BatchStatus::Applied);
    assert_eq!(history.operations[0].producer_id, id);
}
