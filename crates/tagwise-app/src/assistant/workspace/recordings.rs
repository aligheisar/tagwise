use std::{
    io::Read,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Cancel;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    MusicBrainz,
    Itunes,
    Deezer,
}

impl Source {
    const ALL: [Self; 3] = [Self::MusicBrainz, Self::Itunes, Self::Deezer];

    fn name(self) -> &'static str {
        match self {
            Self::MusicBrainz => "MusicBrainz",
            Self::Itunes => "iTunes",
            Self::Deezer => "Deezer",
        }
    }

    fn request(
        self,
        client: &reqwest::blocking::Client,
        title: &str,
        artist: &str,
    ) -> reqwest::blocking::RequestBuilder {
        let term = format!("{artist} {title}");
        match self {
            Self::MusicBrainz => {
                let quote =
                    |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
                let mut query = format!("recording:{}", quote(title));
                if !artist.is_empty() {
                    query.push_str(&format!(" AND artist:{}", quote(artist)));
                }
                client
                    .get("https://musicbrainz.org/ws/2/recording")
                    .query(&[("query", query.as_str()), ("fmt", "json"), ("limit", "4")])
            }
            Self::Itunes => client.get("https://itunes.apple.com/search").query(&[
                ("term", term.trim()),
                ("media", "music"),
                ("entity", "song"),
                ("limit", "4"),
            ]),
            Self::Deezer => client
                .get("https://api.deezer.com/search/track")
                .query(&[("q", term.trim()), ("limit", "4")]),
        }
    }

    fn parse(self, response: &Value) -> Result<Vec<Value>> {
        ensure!(
            response["error"].is_null(),
            "{} returned an API error",
            self.name()
        );
        let (items, title) = match self {
            Self::MusicBrainz => ("recordings", "title"),
            Self::Itunes => ("results", "trackName"),
            Self::Deezer => ("data", "title"),
        };
        let items = response[items]
            .as_array()
            .with_context(|| format!("Unexpected {} response", self.name()))?;
        Ok(items.iter().filter_map(|item| {
            let title = item[title].as_str().filter(|title| !title.trim().is_empty())?;
            Some(match self {
                Self::MusicBrainz => json!({
                    "id": item["id"], "url": item["id"].as_str().map(|id| format!("https://musicbrainz.org/recording/{id}")),
                    "title": title, "score": item["score"], "duration_ms": item["length"],
                    "disambiguation": item["disambiguation"],
                    "artists": item["artist-credit"].as_array().into_iter().flatten().take(4).filter_map(|credit| credit["name"].as_str()).collect::<Vec<_>>(),
                    "releases": item["releases"].as_array().into_iter().flatten().take(4).filter_map(|release| release["title"].as_str()).collect::<Vec<_>>(),
                }),
                Self::Itunes => json!({
                    "id": item["trackId"], "url": item["trackViewUrl"], "title": title,
                    "artists": item["artistName"].as_str().into_iter().collect::<Vec<_>>(),
                    "releases": item["collectionName"].as_str().into_iter().collect::<Vec<_>>(),
                    "duration_ms": item["trackTimeMillis"], "genre": item["primaryGenreName"],
                    "release_date": item["releaseDate"], "track_number": item["trackNumber"],
                    "disc_number": item["discNumber"],
                }),
                Self::Deezer => json!({
                    "id": item["id"], "url": item["link"], "title": title,
                    "artists": item["artist"]["name"].as_str().into_iter().collect::<Vec<_>>(),
                    "releases": item["album"]["title"].as_str().into_iter().collect::<Vec<_>>(),
                    "duration_ms": item["duration"].as_u64().and_then(|seconds| seconds.checked_mul(1000)),
                    "version": item["title_version"],
                }),
            })
        }).take(4).collect())
    }
}

static LAST_SEARCH: [Mutex<Option<Instant>>; 3] = [const { Mutex::new(None) }; 3];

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
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!(
            "TagWise/",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/aligheisar/tagwise)"
        ))
        .build()?;
    search_sources(source, cancel, |source| {
        let interval = Duration::from_secs(if source == Source::Itunes { 3 } else { 1 });
        {
            let mut last = LAST_SEARCH[source as usize].lock().unwrap();
            while let Some(wait) = last.and_then(|time| interval.checked_sub(time.elapsed())) {
                ensure!(!cancel.cancelled(), "Assistant turn cancelled");
                std::thread::sleep(wait.min(Duration::from_millis(100)));
            }
            ensure!(!cancel.cancelled(), "Assistant turn cancelled");
            *last = Some(Instant::now());
        }
        let response = source
            .request(&client, title, artist)
            .send()?
            .error_for_status()?;
        source.parse(&serde_json::from_reader(response.take(2 * 1024 * 1024))?)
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
            source.parse(&json!({"results":[{
                "trackName":"Example","artistName":"Artist","collectionName":"Album",
                "previewUrl":"https://example.com/audio","artworkUrl100":"https://example.com/art"
            }]}))
        })
        .unwrap();
        assert_eq!(result["recordings"][0]["artists"], json!(["Artist"]));
        assert_eq!(result["recordings"][0]["releases"], json!(["Album"]));
        assert!(!result.to_string().contains("example.com"));
        assert!(Source::Deezer.parse(&json!({"error":{"code":4}})).is_err());
        assert_eq!(
            Source::Deezer
                .parse(&json!({"data":[{"title":"Example","duration":30}]}))
                .unwrap()[0]["duration_ms"],
            30_000
        );
    }
}
