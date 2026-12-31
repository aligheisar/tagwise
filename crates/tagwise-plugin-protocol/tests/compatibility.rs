use tagwise_plugin_protocol::*;

#[test]
fn version_one_describe_wire_format_is_stable() {
    let json = br#"{"protocol_version":1,"payload":{"type":"describe"}}"#;
    assert!(matches!(decode::<Request>(json), Ok(Request::Describe {})));
    assert_eq!(encode(&Request::Describe {}).unwrap(), json);
}

#[test]
fn incompatible_version_is_reported_before_payload_validation() {
    let error = decode::<Response>(br#"{"protocol_version":2,"future_payload":[]}"#).unwrap_err();
    assert!(matches!(error, Error::Version { found: 2 }));
    assert!(error.to_string().contains("rebuild"));
}

#[test]
fn malformed_or_extended_v1_messages_are_rejected() {
    for invalid in [
        r#"{"protocol_version":1,"payload":{"type":"future"}}"#,
        r#"{"protocol_version":1,"payload":{"type":"describe","extra":true}}"#,
        r#"{"protocol_version":1,"payload":{"type":"describe"}}{}"#,
        r#"{"payload":{"type":"describe"}}"#,
        r#"{"protocol_version":1,"payload":{"type":"output","output":{"proposals":[{"target":{"type":"file","id":"f"},"kind":{"type":"remove_artwork"},"review":"accepted"}],"diagnostics":[]}}}"#,
    ] {
        assert!(decode::<Request>(invalid.as_bytes()).is_err());
        assert!(decode::<Response>(invalid.as_bytes()).is_err());
    }
}

#[test]
fn typed_arguments_resolve_defaults_and_enforce_schema() {
    let mut metadata = ProducerMetadata {
        id: "p".into(),
        name: "producer".into(),
        title: "Producer".into(),
        description: String::new(),
        version: "1".into(),
        impact: None,
        tags: vec![],
        arguments: vec![ProducerArgument {
            name: "count".into(),
            description: String::new(),
            required: true,
            kind: ArgumentKind::Integer {
                min: Some(1),
                max: Some(3),
            },
            value: Some(ArgumentValue::Integer(2)),
        }],
    };
    let legacy = br#"{"protocol_version":1,"payload":{"type":"metadata","metadata":{"id":"p","name":"producer","title":"Producer","description":"","version":"1","tags":[],"arguments":[]}}}"#;
    let Response::Metadata {
        metadata: legacy_metadata,
    } = decode(legacy).unwrap()
    else {
        panic!("expected producer metadata");
    };
    assert!(legacy_metadata.impact.is_none());

    assert_eq!(
        metadata.resolve_arguments(Arguments::new()).unwrap()["count"],
        ArgumentValue::Integer(2)
    );
    for value in [ArgumentValue::Integer(4), ArgumentValue::String("2".into())] {
        assert!(
            metadata
                .resolve_arguments([("count".into(), value)].into())
                .is_err()
        );
    }
    assert!(
        metadata
            .resolve_arguments([("unknown".into(), ArgumentValue::Boolean(true))].into())
            .is_err()
    );
    metadata.arguments[0].value = None;
    assert!(metadata.validate().is_ok());
    assert!(metadata.resolve_arguments(Arguments::new()).is_err());
    metadata.arguments.push(metadata.arguments[0].clone());
    assert!(metadata.validate().is_err());
}
