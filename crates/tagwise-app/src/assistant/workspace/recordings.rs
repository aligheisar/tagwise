use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tagwise_builtins::catalog;
pub(super) use tagwise_builtins::catalog::Source;

use crate::Cancel;

fn parse(source: Source, response: &Value) -> Result<Vec<Value>> {
    ensure!(
        response["error"].is_null(),
        "{} returned an API error",
        source.name()
    );
    let (items, title) = match source {
        Source::MusicBrainz => ("recordings", "title"),
        Source::Itunes => ("results", "trackName"),
        Source::Deezer => ("data", "title"),
    };
    let items = response[items]
        .as_array()
        .with_context(|| format!("Unexpected {} response", source.name()))?;
    Ok(items.iter().filter_map(|item| {
            let title = item[title].as_str().filter(|title| !title.trim().is_empty())?;
            Some(match source {
                Source::MusicBrainz => json!({
                    "id": item["id"], "url": item["id"].as_str().map(|id| format!("https://catalog.org/recording/{id}")),
                    "title": title, "score": item["score"], "duration_ms": item["length"],
                    "disambiguation": item["disambiguation"],
                    "artists": item["artist-credit"].as_array().into_iter().flatten().take(4).filter_map(|credit| credit["name"].as_str()).collect::<Vec<_>>(),
                    "releases": item["releases"].as_array().into_iter().flatten().take(4).filter_map(|release| release["title"].as_str()).collect::<Vec<_>>(),
                }),
                Source::Itunes => json!({
                    "id": item["trackId"], "url": item["trackViewUrl"], "title": title,
                    "artists": item["artistName"].as_str().into_iter().collect::<Vec<_>>(),
                    "releases": item["collectionName"].as_str().into_iter().collect::<Vec<_>>(),
                    "duration_ms": item["trackTimeMillis"], "genre": item["primaryGenreName"],
                    "release_date": item["releaseDate"], "track_number": item["trackNumber"],
                    "disc_number": item["discNumber"],
                }),
                Source::Deezer => json!({
                    "id": item["id"], "url": item["link"], "title": title,
                    "artists": item["artist"]["name"].as_str().into_iter().collect::<Vec<_>>(),
                    "releases": item["album"]["title"].as_str().into_iter().collect::<Vec<_>>(),
                    "duration_ms": item["duration"].as_u64().and_then(|seconds| seconds.checked_mul(1000)),
                    "version": item["title_version"],
                }),
            })
        }).take(4).collect())
}
pub(super) fn search(
    title: &str,
    artist: &str,
    source: Option<Source>,
    cancel: &Cancel,
) -> Result<Value> {
    let title = title.trim();
    let artist = artist.trim();
    ensure!(
        !title.is_empty() && title.len() <= 200 && artist.len() <= 200,
        "A short title and optional artist are required"
    );
    let client = catalog::catalog_client()?;
    search_sources(source, cancel, |source| {
        let response = source.text_search(&client, title, artist, "4", || cancel.cancelled())?;
        parse(source, &response)
    })
}

fn search_sources(
    source: Option<Source>,
    cancel: &Cancel,
    mut lookup: impl FnMut(Source) -> Result<Vec<Value>>,
) -> Result<Value> {
    let mut attempts = Vec::new();
    let sources = if source.is_some() {
        source.as_slice()
    } else {
        &Source::ALL
    };
    for &source in sources {
        ensure!(!cancel.cancelled(), "Assistant turn cancelled");
        let result = lookup(source);
        ensure!(!cancel.cancelled(), "Assistant turn cancelled");
        match result {
            Ok(recordings) if !recordings.is_empty() => {
                return Ok(
                    json!({"source": source.name(), "recordings": recordings, "previous_attempts": attempts}),
                );
            }
            Ok(_) => attempts.push(json!({"source":source.name(),"status":"no matches"})),
            Err(error) => attempts.push(
                json!({"source":source.name(),"status":"unavailable","detail":error.to_string()}),
            ),
        }
    }
    Ok(json!({"recordings":[],"attempts":attempts}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_after_errors_and_empty_results() {
        let result = search_sources(None, &Cancel::default(), |source| match source {
            Source::MusicBrainz => anyhow::bail!("service unavailable"),
            Source::Itunes => Ok(Vec::new()),
            Source::Deezer => Ok(vec![json!({"title":"Example"})]),
        })
        .unwrap();
        assert_eq!(result["source"], "Deezer");
        assert_eq!(result["previous_attempts"][0]["status"], "unavailable");
        assert_eq!(result["previous_attempts"][1]["status"], "no matches");
    }

    #[test]
    fn named_source_stays_scoped_and_ignores_media_fields() {
        let result = search_sources(Some(Source::Itunes), &Cancel::default(), |source| {
            assert_eq!(source, Source::Itunes);
            parse(source, &json!({"results":[{
                "trackName":"Example","artistName":"Artist","collectionName":"Album",
                "previewUrl":"https://example.com/audio","artworkUrl100":"https://example.com/art"
            }]}))
        })
        .unwrap();
        assert_eq!(result["recordings"][0]["artists"], json!(["Artist"]));
        assert_eq!(result["recordings"][0]["releases"], json!(["Album"]));
        assert!(!result.to_string().contains("example.com"));
        assert!(parse(Source::Deezer, &json!({"error":{"code":4}})).is_err());
        assert_eq!(
            parse(
                Source::Deezer,
                &json!({"data":[{"title":"Example","duration":30}]})
            )
            .unwrap()[0]["duration_ms"],
            30_000
        );
    }
}
