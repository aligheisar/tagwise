use tagwise_sdk::{
    ArgumentKind, ArgumentValue, Arguments, LibrarySnapshot, OperationKind, Producer,
    ProducerArgument, ProducerMetadata, ProducerOutput, Proposal, ProposalTarget,
};

struct ArtistTag;

impl Producer for ArtistTag {
    fn metadata(&self) -> ProducerMetadata {
        ProducerMetadata {
            impact: Some(tagwise_sdk::ProducerImpact {
                uses: vec!["Current artist tag".into(), "artist argument".into()],
                changes: vec![tagwise_sdk::ProducerChange::new(
                    "Set or replace the artist tag when the value differs",
                )],
            }),
            id: "example.artist-tag".into(),
            name: "artist-tag".into(),
            title: "Set artist tag".into(),
            description: "Propose a new artist tag for indexed files.".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            tags: vec!["metadata".into()],
            arguments: vec![ProducerArgument {
                name: "artist".into(),
                description: "Artist tag to set".into(),
                required: true,
                kind: ArgumentKind::String { choices: None },
                value: None,
            }],
        }
    }

    fn run(
        &self,
        library: LibrarySnapshot,
        mut arguments: Arguments,
    ) -> Result<ProducerOutput, String> {
        let Some(ArgumentValue::String(artist)) = arguments.remove("artist") else {
            return Err("artist is required".into());
        };
        let proposals = library
            .files
            .into_iter()
            .filter_map(|file| {
                let values = vec![artist.clone()];
                if file.tags.get("artist") == Some(&values) {
                    return None;
                }
                Some(Proposal {
                    target: ProposalTarget::File { id: file.id },
                    kind: OperationKind::UpdateTags {
                        tags: [("artist".into(), values)].into(),
                    },
                })
            })
            .collect();
        Ok(ProducerOutput {
            proposals,
            ..ProducerOutput::default()
        })
    }
}

fn main() -> Result<(), tagwise_sdk::Error> {
    tagwise_sdk::serve(ArtistTag)
}
