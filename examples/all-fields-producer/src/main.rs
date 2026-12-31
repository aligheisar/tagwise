use tagwise_sdk::{
    Arguments, LibrarySnapshot, OperationKind, Producer, ProducerMetadata, ProducerOutput,
    Proposal, ProposalTarget,
};

struct AllFields;

const TAG_VALUES: [(&str, &str); 14] = [
    ("title", "Test Title"),
    ("artist", "Test Artist"),
    ("album", "Test Album"),
    ("album_artist", "Test Album Artist"),
    ("genre", "Jazz"),
    ("date", "2024"),
    ("track", "2"),
    ("track_total", "12"),
    ("disc", "1"),
    ("disc_total", "2"),
    ("composer", "Test Composer"),
    ("comment", "Test Comment"),
    ("lyrics", "Test Lyrics"),
    ("copyright", "Test Copyright"),
];

impl Producer for AllFields {
    fn metadata(&self) -> ProducerMetadata {
        ProducerMetadata {
            impact: Some(tagwise_sdk::ProducerImpact {
                uses: vec!["Indexed file IDs".into()],
                changes: vec![tagwise_sdk::ProducerChange::new(format!(
                    "Overwrite tags {}",
                    TAG_VALUES.map(|(field, _)| field).join(", ")
                ))],
            }),
            id: "example.all-fields".into(),
            name: "all-fields".into(),
            title: "Test all text tag fields".into(),
            description: "Overwrite all supported text tags with test values. Use on copies."
                .into(),
            version: env!("CARGO_PKG_VERSION").into(),
            tags: vec!["metadata".into(), "testing".into()],
            arguments: vec![],
        }
    }

    fn run(&self, library: LibrarySnapshot, _: Arguments) -> Result<ProducerOutput, String> {
        let proposals = library
            .files
            .into_iter()
            .map(|file| Proposal {
                target: ProposalTarget::File { id: file.id },
                kind: OperationKind::UpdateTags {
                    tags: TAG_VALUES
                        .into_iter()
                        .map(|(field, value)| (field.to_owned(), vec![value.to_owned()]))
                        .collect(),
                },
            })
            .collect();
        Ok(ProducerOutput {
            proposals,
            ..Default::default()
        })
    }
}

fn main() -> Result<(), tagwise_sdk::Error> {
    tagwise_sdk::serve(AllFields)
}
