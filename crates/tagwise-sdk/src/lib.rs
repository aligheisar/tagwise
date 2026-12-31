//! Implement [Producer] and call [serve] from your binary's main function.
use std::io::{self, Write};

pub use tagwise_plugin_protocol::{
    ArgumentKind, ArgumentValue, Arguments, Artwork, Diagnostic, Error, FileSnapshot,
    LibrarySnapshot, OperationKind, PlacementNotice, ProducerArgument, ProducerChange,
    ProducerImpact, ProducerMetadata, ProducerOutput, Proposal, ProposalTarget, Severity, Tags,
    VERSION,
};
use tagwise_plugin_protocol::{
    MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, Request, Response, check_size, decode, encode,
    read_bounded,
};

pub trait Producer {
    fn metadata(&self) -> ProducerMetadata;

    fn run(&self, library: LibrarySnapshot, arguments: Arguments)
    -> Result<ProducerOutput, String>;
}

/// Read one request from stdin and write one response to stdout.
pub fn serve(producer: impl Producer) -> Result<(), Error> {
    let request = read_bounded(io::stdin().lock(), "stdin", MAX_REQUEST_BYTES)?;
    let response = match decode(&request) {
        Ok(Request::Describe {}) => Response::Metadata {
            metadata: producer.metadata(),
        },
        Ok(Request::Run { library, arguments }) => {
            match producer
                .metadata()
                .resolve_arguments(arguments)
                .map_err(|error| error.to_string())
                .and_then(|arguments| producer.run(library, arguments))
            {
                Ok(output) => Response::Output { output },
                Err(message) => Response::Error { message },
            }
        }
        Err(error) => Response::Error {
            message: error.to_string(),
        },
    };
    let bytes = encode(&response)?;
    check_size(&bytes, "stdout", MAX_RESPONSE_BYTES)?;
    io::stdout().lock().write_all(&bytes)?;
    Ok(())
}
