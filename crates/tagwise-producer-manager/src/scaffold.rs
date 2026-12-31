use std::{fs, path::Path, process::Command};

use anyhow::{Result, anyhow, ensure};
use tagwise_plugin_protocol::ProducerMetadata;

use crate::ProducerManager;

pub(crate) const INSPECTOR_FILE: &str = "tagwise-inspector.json";

impl ProducerManager {
    /// Create a standalone SDK project in the user plugin directory.
    pub fn create_project(
        &self,
        metadata: &ProducerMetadata,
        local_sdk: Option<&Path>,
    ) -> Result<()> {
        metadata.validate()?;
        ensure!(
            metadata.arguments.is_empty(),
            "Define arguments in the generated source"
        );
        let name = &metadata.name;
        ensure!(
            name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "Name must start with a letter and contain only ASCII letters, digits, hyphens or underscores"
        );
        let sdk_dependency = if let Some(path) = local_sdk {
            let sdk = path.canonicalize()?;
            ensure!(
                sdk.join("Cargo.toml").is_file(),
                "Select the tagwise-sdk crate directory"
            );
            let sdk = sdk
                .to_str()
                .ok_or_else(|| anyhow!("SDK path must be UTF-8"))?;
            // TOML basic strings escape backslashes and double quotes. Reject control characters.
            ensure!(
                !sdk.chars().any(char::is_control),
                "SDK path contains control characters"
            );
            let sdk = sdk.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{{ path = \"{sdk}\" }}")
        } else {
            format!("\"={}\"", env!("CARGO_PKG_VERSION"))
        };

        fs::create_dir_all(&self.installed)?;
        let destination = self.installed.join(name);
        ensure!(
            !destination.exists(),
            "{} already exists",
            destination.display()
        );
        let staging = tempfile::tempdir_in(&self.installed)?;
        // Hidden work directories are ignored by discovery.
        fs::create_dir(staging.path().join("src"))?;
        fs::write(
            staging.path().join("Cargo.toml"),
            format!(
                "[package]\nname = {name:?}\nversion = {:?}\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\ntagwise-sdk = {sdk_dependency}\nserde_json = \"1\"\n",
                metadata.version,
            ),
        )?;
        let source = format!(
            r#"use tagwise_sdk::{{Arguments, LibrarySnapshot, Producer, ProducerMetadata, ProducerOutput}};

struct CustomProducer;

impl Producer for CustomProducer {{
    fn metadata(&self) -> ProducerMetadata {{
        serde_json::from_value(serde_json::json!({{
            "id": {:?},
            "name": {:?},
            "title": {:?},
            "description": {:?},
            "version": env!("CARGO_PKG_VERSION"),
            "tags": {:?},
            "arguments": [],
        }}))
        .expect("valid producer metadata")
    }}

    fn run(&self, _library: LibrarySnapshot, _arguments: Arguments) -> Result<ProducerOutput, String> {{
        // Add proposals for the indexed library here.
        Ok(ProducerOutput::default())
    }}
}}

fn main() -> Result<(), tagwise_sdk::Error> {{
    tagwise_sdk::serve(CustomProducer)
}}
"#,
            metadata.id, name, metadata.title, metadata.description, metadata.tags
        );
        fs::write(staging.path().join("src/main.rs"), source)?;
        fs::write(
            staging.path().join(INSPECTOR_FILE),
            serde_json::to_vec_pretty(metadata.impact.as_ref().unwrap_or(&Default::default()))?,
        )?;
        super::registry::checked(
            Command::new(&self.cargo)
                .current_dir(staging.path())
                .arg("generate-lockfile"),
            "cargo generate-lockfile",
        )?;
        fs::rename(staging.path(), destination)?;
        Ok(())
    }
}
