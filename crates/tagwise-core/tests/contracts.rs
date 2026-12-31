use std::collections::BTreeMap;
use tagwise_core::*;

fn state() -> ExpectedFileState {
    ExpectedFileState {
        size: 12,
        modified_unix_nanos: -1,
        content_hash: Some("sha256:abc".into()),
        scan_stamp: None,
    }
}
fn operation(kind: OperationKind) -> Operation {
    Operation {
        id: "op".into(),
        library_id: "lib".into(),
        target: "music/a.mp3".into(),
        file_id: Some("file".into()),
        producer_id: "producer".into(),
        kind,
        expected: state(),
        review: ReviewStatus::Pending,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    }
}
fn artwork() -> Artwork {
    Artwork {
        mime_type: "image/png".into(),
        description: None,
        data: vec![1, 2, 3],
    }
}
fn argument(kind: ArgumentKind, value: Option<ArgumentValue>) -> ProducerArgument {
    ProducerArgument {
        name: "arg".into(),
        description: String::new(),
        required: true,
        kind,
        value,
    }
}

#[test]
fn every_operation_round_trips_with_stable_discriminator() {
    let tags = BTreeMap::from([("artist".into(), vec!["A".into(), "B".into()])]);
    let kinds = [
        ("update_tags", OperationKind::UpdateTags { tags }),
        (
            "update_tags",
            OperationKind::UpdateTags {
                tags: BTreeMap::from([("artist".into(), vec![])]),
            },
        ),
        (
            "remove_tags",
            OperationKind::RemoveTags {
                fields: vec!["artist".into()],
            },
        ),
        (
            "rename_file",
            OperationKind::RenameFile {
                destination: "music/b.mp3".into(),
            },
        ),
        (
            "move_file",
            OperationKind::MoveFile {
                destination: "other/a.mp3".into(),
                remove_empty_source_folders: false,
            },
        ),
        (
            "rename_directory",
            OperationKind::RenameDirectory {
                destination: "other".into(),
            },
        ),
        (
            "move_directory",
            OperationKind::MoveDirectory {
                destination: "other/music".into(),
            },
        ),
        (
            "update_artwork",
            OperationKind::UpdateArtwork { artwork: artwork() },
        ),
        ("remove_artwork", OperationKind::RemoveArtwork {}),
    ];
    for (name, kind) in kinds {
        let original = operation(kind);
        assert_eq!(original.validate(), Ok(()), "{name}");
        let json = serde_json::to_value(&original).unwrap();
        assert_eq!(json["kind"]["type"], name);
        assert_eq!(serde_json::from_value::<Operation>(json).unwrap(), original);
    }
}

#[test]
fn malformed_operations_and_conflicts_are_rejected() {
    let invalid = [
        OperationKind::UpdateTags {
            tags: BTreeMap::new(),
        },
        OperationKind::RemoveTags {
            fields: vec![" ".into()],
        },
        OperationKind::RenameFile {
            destination: "music/a.mp3".into(),
        },
        OperationKind::MoveDirectory {
            destination: " ".into(),
        },
        OperationKind::UpdateArtwork {
            artwork: Artwork {
                data: vec![],
                ..artwork()
            },
        },
    ];
    for kind in invalid {
        assert!(operation(kind).validate().is_err());
    }
    let mut op = operation(OperationKind::RemoveArtwork {});
    op.file_id = Some(" ".into());
    assert!(op.validate().is_err());
    op.file_id = None;
    op.execution = ExecutionStatus::Conflict;
    assert!(op.validate().is_err());
    op.conflict = Some(Conflict {
        reason: "changed".into(),
        expected: state(),
        actual: None,
    });
    assert!(op.validate().is_ok());
    op.conflict.as_mut().unwrap().expected.size += 1;
    assert!(op.validate().is_err());
    assert!(
        serde_json::from_str::<OperationKind>(r#"{"type":"remove_artwork","extra":1}"#).is_err()
    );
    assert!(serde_json::from_str::<OperationKind>(r#"{"type":"move_file"}"#).is_err());
    assert!(serde_json::from_str::<OperationKind>(r#"{"type":"other"}"#).is_err());
}

#[test]
fn argument_types_ranges_choices_and_missing_values() {
    let cases = [
        (
            argument(ArgumentKind::Boolean, Some(ArgumentValue::Boolean(true))),
            true,
        ),
        (
            argument(
                ArgumentKind::Boolean,
                Some(ArgumentValue::String("true".into())),
            ),
            false,
        ),
        (
            argument(
                ArgumentKind::Integer {
                    min: Some(1),
                    max: Some(3),
                },
                Some(ArgumentValue::Integer(1)),
            ),
            true,
        ),
        (
            argument(
                ArgumentKind::Integer {
                    min: Some(1),
                    max: Some(3),
                },
                Some(ArgumentValue::Integer(4)),
            ),
            false,
        ),
        (
            argument(
                ArgumentKind::Integer {
                    min: Some(4),
                    max: Some(3),
                },
                None,
            ),
            false,
        ),
        (
            argument(
                ArgumentKind::String {
                    choices: Some(vec!["a".into()]),
                },
                Some(ArgumentValue::String("b".into())),
            ),
            false,
        ),
        (
            argument(
                ArgumentKind::String {
                    choices: Some(vec![" ".into()]),
                },
                None,
            ),
            false,
        ),
        (
            argument(ArgumentKind::String { choices: None }, None),
            false,
        ),
    ];
    for (a, valid) in cases {
        assert_eq!(a.validate().is_ok(), valid);
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<ProducerArgument>(&json).unwrap(), a);
    }
    let mut optional = argument(ArgumentKind::Boolean, None);
    optional.required = false;
    assert!(optional.validate().is_ok());
    assert!(
        serde_json::from_str::<ArgumentValue>(r#"{"type":"boolean","value":true,"extra":1}"#)
            .is_err()
    );
}

#[test]
fn batch_rejects_duplicate_ids_and_other_libraries() {
    let op = operation(OperationKind::RemoveArtwork {});
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op.clone()],
    };
    assert!(batch.validate().is_ok());
    let json = serde_json::to_string(&batch).unwrap();
    assert_eq!(
        serde_json::from_str::<OperationBatch>(&json).unwrap(),
        batch
    );
    batch.operations.push(op);
    assert!(batch.validate().is_err());
    batch.operations[1].id = "other".into();
    batch.operations[1].library_id = "elsewhere".into();
    assert!(batch.validate().is_err());
}

#[test]
fn snapshots_and_producers_round_trip_and_validate() {
    let file = IndexedFile {
        id: "file".into(),
        library_id: "lib".into(),
        path: "a.mp3".into(),
        missing: false,
        scan_error: None,
        state: state(),
        metadata: MetadataSnapshot {
            tags: BTreeMap::from([("artist".into(), vec!["one".into(), "two".into()])]),
            artwork: vec![artwork()],
        },
    };
    let json = serde_json::to_string(&file).unwrap();
    assert_eq!(serde_json::from_str::<IndexedFile>(&json).unwrap(), file);
    let mut producer = Producer {
        id: "p".into(),
        name: "p".into(),
        title: "Producer".into(),
        description: String::new(),
        version: "1".into(),
        api_version: "1".into(),
        tags: vec![],
        arguments: vec![argument(
            ArgumentKind::Boolean,
            Some(ArgumentValue::Boolean(true)),
        )],
        enabled: true,
        order: 0,
    };
    assert!(producer.validate().is_ok());
    let json = serde_json::to_string(&producer).unwrap();
    assert_eq!(serde_json::from_str::<Producer>(&json).unwrap(), producer);
    producer.arguments.push(producer.arguments[0].clone());
    assert!(producer.validate().is_err());
    let library = Library {
        id: "lib".into(),
        name: "Music".into(),
        root: "/music".into(),
    };
    let json = serde_json::to_string(&library).unwrap();
    assert_eq!(serde_json::from_str::<Library>(&json).unwrap(), library);
}
