//! Catalog search shared by the online tag producer and workspace chat.

use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde_json::Value;
use tagwise_sdk::{
    ArgumentKind, ArgumentValue, Arguments, Diagnostic, FileSnapshot, LibrarySnapshot,
    OperationKind, ProducerArgument, ProducerChange, ProducerImpact, ProducerMetadata,
    ProducerOutput, Proposal, ProposalTarget, Severity, Tags,
};

pub const ID: &str = "musicbrainz-tags";
pub const TITLE: &str = "Look Up Tags Online";

const REPLACE: &str = "replace_existing";
const FORCE_REFRESH: &str = "force_refresh";
const SOURCES: &str = "sources";
const REQUESTS_PER_CATALOG: usize = 3;
static REQUEST_BUDGETS: [RequestBudget; 3] = [const {
    RequestBudget {
        schedule: Mutex::new(RequestSchedule {
            starts: VecDeque::new(),
            next_start: None,
        }),
        waiting: AtomicUsize::new(0),
    }
}; 3];

struct RequestBudget {
    schedule: Mutex<RequestSchedule>,
    waiting: AtomicUsize,
}

struct RequestSchedule {
    starts: VecDeque<Instant>,
    next_start: Option<Instant>,
}

impl RequestSchedule {
    fn wait(&self, now: Instant, count: usize, window: Duration) -> Option<Duration> {
        let pacing = self
            .next_start
            .map(|next| next.saturating_duration_since(now))
            .unwrap_or_default();
        let window_wait = if self.starts.len() >= count {
            window.saturating_sub(now.saturating_duration_since(self.starts[0]))
        } else {
            Duration::ZERO
        };
        let wait = pacing.max(window_wait);
        (!wait.is_zero()).then_some(wait)
    }

    fn reserve(
        &mut self,
        now: Instant,
        count: usize,
        window: Duration,
        gap: Duration,
    ) -> Option<Duration> {
        if let Some(wait) = self.wait(now, count, window) {
            return Some(wait);
        }
        let wait = reserve_request(&mut self.starts, now, count, window);
        self.defer(now, gap);
        wait
    }

    fn defer(&mut self, now: Instant, delay: Duration) {
        if let Some(next) = now.checked_add(delay) {
            self.next_start = self.next_start.max(Some(next));
        }
    }
}

fn retry_delay(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    now: SystemTime,
) -> Option<Duration> {
    let header = headers.get(reqwest::header::RETRY_AFTER);
    if status != reqwest::StatusCode::TOO_MANY_REQUESTS
        && !(header.is_some()
            && matches!(
                status,
                reqwest::StatusCode::SERVICE_UNAVAILABLE | reqwest::StatusCode::FORBIDDEN
            ))
    {
        return None;
    }
    let delay = header
        .and_then(|header| header.to_str().ok())
        .and_then(|text| {
            text.parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(text)
                        .ok()
                        .map(|date| date.duration_since(now).unwrap_or_default())
                })
        })
        .unwrap_or(Duration::from_secs(60));
    Some(delay.max(Duration::from_secs(3)))
}

struct WaitingRequest<'a>(&'a AtomicUsize);

impl<'a> WaitingRequest<'a> {
    fn new(waiting: &'a AtomicUsize) -> Self {
        waiting.fetch_add(1, Ordering::Relaxed);
        Self(waiting)
    }
}

impl Drop for WaitingRequest<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn reserve_request(
    starts: &mut VecDeque<Instant>,
    now: Instant,
    count: usize,
    window: Duration,
) -> Option<Duration> {
    while starts
        .front()
        .is_some_and(|start| now.duration_since(*start) >= window)
    {
        starts.pop_front();
    }
    if starts.len() < count {
        starts.push_back(now);
        None
    } else {
        Some(window - now.duration_since(starts[0]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    MusicBrainz,
    Itunes,
    Deezer,
}

impl Source {
    pub const ALL: [Self; 3] = [Self::MusicBrainz, Self::Itunes, Self::Deezer];

    pub fn name(self) -> &'static str {
        match self {
            Self::MusicBrainz => "MusicBrainz",
            Self::Itunes => "iTunes",
            Self::Deezer => "Deezer",
        }
    }

    fn rate_limit(self) -> (usize, Duration) {
        if self == Self::Itunes {
            (20, Duration::from_secs(60))
        } else {
            (1, Duration::from_secs(1))
        }
    }

    fn rate_wait(self, require_waiter: bool) -> Option<Duration> {
        let budget = &REQUEST_BUDGETS[self as usize];
        if require_waiter && budget.waiting.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let (count, window) = self.rate_limit();
        budget
            .schedule
            .lock()
            .expect("Catalog rate limit lock")
            .wait(Instant::now(), count, window)
    }

    pub fn text_search(
        self,
        client: &Client,
        title: &str,
        artist: &str,
        limit: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let term = format!("{artist} {title}");
        let query = match self {
            Self::MusicBrainz => {
                return search(client, &text_query(title, artist), limit, cancelled);
            }
            Self::Itunes => client.get("https://itunes.apple.com/search").query(&[
                ("term", term.trim()),
                ("media", "music"),
                ("entity", "song"),
                ("limit", limit),
            ]),
            Self::Deezer => client
                .get("https://api.deezer.com/search/track")
                .query(&[("q", term.trim()), ("limit", limit)]),
        };
        let response = self.fetch(query, cancelled)?;
        ensure!(
            response["error"].is_null(),
            "{} returned an API error",
            self.name()
        );
        Ok(response)
    }

    fn fetch(
        self,
        request: reqwest::blocking::RequestBuilder,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let budget = &REQUEST_BUDGETS[self as usize];
        let retry = (self == Self::Itunes)
            .then(|| request.try_clone())
            .flatten();
        self.wait_for_slot(&cancelled)?;
        let mut response = request.send().map_err(reqwest::Error::without_url)?;
        if self == Self::Itunes
            && let Some(delay) =
                retry_delay(response.status(), response.headers(), SystemTime::now())
        {
            budget
                .schedule
                .lock()
                .expect("Catalog rate limit lock")
                .defer(Instant::now(), delay);
            if let Some(retry) = retry {
                drop(response);
                self.wait_for_slot(&cancelled)?;
                response = retry.send().map_err(reqwest::Error::without_url)?;
                if let Some(delay) =
                    retry_delay(response.status(), response.headers(), SystemTime::now())
                {
                    budget
                        .schedule
                        .lock()
                        .expect("Catalog rate limit lock")
                        .defer(Instant::now(), delay);
                }
            }
        }
        let response = response
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        const MAX_BODY: u64 = 2 * 1024 * 1024;
        let mut body = Vec::new();
        response.take(MAX_BODY + 1).read_to_end(&mut body)?;
        ensure!(
            body.len() as u64 <= MAX_BODY,
            "{} response was too large",
            self.name()
        );
        Ok(serde_json::from_slice(&body)?)
    }

    fn wait_for_slot(self, cancelled: impl Fn() -> bool) -> Result<()> {
        let (count, window) = self.rate_limit();
        let budget = &REQUEST_BUDGETS[self as usize];
        let gap = if self == Self::Itunes {
            Duration::from_millis(fastrand::u64(3_000..=4_000))
        } else {
            Duration::ZERO
        };
        let mut waiting = None;
        loop {
            let wait = {
                let mut schedule = budget.schedule.lock().expect("Catalog rate limit lock");
                ensure!(!cancelled(), "Online tag lookup cancelled");
                schedule.reserve(Instant::now(), count, window, gap)
            };
            let Some(wait) = wait else {
                return Ok(());
            };
            waiting.get_or_insert_with(|| WaitingRequest::new(&budget.waiting));
            thread::sleep(wait.min(Duration::from_millis(100)));
        }
    }
}

pub fn catalog_client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!(
            "TagWise/",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/aligheisar/tagwise)"
        ))
        .build()?)
}

pub fn text_query(title: &str, artist: &str) -> String {
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let mut query = format!("recording:{}", quote(title));
    if !artist.is_empty() {
        query.push_str(&format!(" AND artist:{}", quote(artist)));
    }
    query
}

fn search(
    client: &Client,
    query: &str,
    limit: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Value> {
    Source::MusicBrainz.fetch(
        client
            .get("https://musicbrainz.org/ws/2/recording")
            .query(&[("query", query), ("fmt", "json"), ("limit", limit)]),
        cancelled,
    )
}

pub(crate) fn metadata() -> ProducerMetadata {
    ProducerMetadata {
        id: ID.into(),
        name: ID.into(),
        title: TITLE.into(),
        description:
            "Look up ISRC or title and artist in MusicBrainz, with iTunes and Deezer as fallbacks."
                .into(),
        tags: vec!["metadata".into(), "online".into()],
        arguments: vec![
            ProducerArgument {
                name: SOURCES.into(),
                description: "Select catalogs and set their lookup order. The first catalog that proposes edits wins for each track.".into(),
                required: false,
                kind: ArgumentKind::MultiSelect { choices: source_names() },
                value: Some(ArgumentValue::MultiSelect(source_names())),
            },
            ProducerArgument {
                name: REPLACE.into(),
                description: "Propose corrections to existing tags as well as filling missing fields."
                    .into(),
                required: false,
                kind: ArgumentKind::Boolean,
                value: Some(ArgumentValue::Boolean(false)),
            },
            ProducerArgument {
                name: FORCE_REFRESH.into(),
                description: "Fetch fresh catalog results for this run and update the saved cache."
                    .into(),
                required: false,
                kind: ArgumentKind::Boolean,
                value: Some(ArgumentValue::Boolean(false)),
            },
        ],
        impact: Some(ProducerImpact {
            uses: [
                "ISRC, title, and artist tags for online search",
                "album tag for local release matching",
            ]
            .map(str::to_owned)
            .into(),
            changes: vec![
                ProducerChange::new("Fill missing recording and release tags from online catalogs"),
                ProducerChange::when_enabled(
                    "Correct existing tags using online catalogs",
                    REPLACE,
                ),
            ],
        }),
        version: "1.0.0".into(),
    }
}

fn source_names() -> Vec<String> {
    Source::ALL.map(|source| source.name().to_owned()).into()
}

fn selected_sources(arguments: &Arguments) -> Result<Vec<Source>> {
    let Some(value) = arguments.get(SOURCES) else {
        return Ok(Source::ALL.into());
    };
    let ArgumentValue::MultiSelect(names) = value else {
        anyhow::bail!("sources must be a list of catalog names");
    };
    names
        .iter()
        .map(|name| {
            Source::ALL
                .into_iter()
                .find(|source| source.name() == name)
                .with_context(|| format!("Unknown catalog {name:?}"))
        })
        .collect()
}

pub fn run(
    library: LibrarySnapshot,
    arguments: &Arguments,
    cache_path: Option<&Path>,
    cancelled: impl Fn() -> bool + Sync,
    keep_partial: impl Fn() -> bool,
    progress: impl Fn(LookupProgress),
) -> Result<ProducerOutput> {
    let replace = matches!(arguments.get(REPLACE), Some(ArgumentValue::Boolean(true)));
    let force_refresh = matches!(
        arguments.get(FORCE_REFRESH),
        Some(ArgumentValue::Boolean(true))
    );
    let sources = selected_sources(arguments)?;
    if sources.is_empty() {
        return Ok(ProducerOutput {
            proposals: Vec::new(),
            diagnostics: vec![Diagnostic {
                severity: Severity::Info,
                message: "No online tag catalogs selected.".into(),
                placement: None,
            }],
        });
    }
    let client = catalog_client()?;
    let cache = cache_path.and_then(|path| match CatalogCache::open(path) {
        Ok(cache) => Some(cache),
        Err(error) => {
            progress(LookupProgress::Message(format!(
                "Online tag cache unavailable: {error}"
            )));
            None
        }
    });
    run_catalogs(
        &library.files,
        &sources,
        replace,
        cancelled,
        keep_partial,
        progress,
        |source, query, cancelled| {
            let fetch = || match query {
                Query::Recording(query) => search(&client, query, "25", cancelled),
                Query::Text { title, artist } => {
                    source.text_search(&client, title, artist, "25", cancelled)
                }
                Query::Album {
                    album,
                    seed_title,
                    seed_artist,
                } => itunes_album(&client, album, seed_title, seed_artist, cancelled),
            };
            match &cache {
                Some(cache) => cache.lookup(source, query, force_refresh, fetch),
                None => CatalogResults::parse(source, fetch()?),
            }
        },
    )
}

struct CatalogCache(Mutex<rusqlite::Connection>);

impl CatalogCache {
    fn open(path: &Path) -> Result<Self> {
        let conn = rusqlite::Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(500))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS responses (
                source TEXT NOT NULL, query TEXT NOT NULL, response TEXT NOT NULL,
                stored_at INTEGER NOT NULL, PRIMARY KEY (source, query)
            );
            DELETE FROM responses WHERE stored_at <= unixepoch() - 604800;",
        )?;
        Ok(Self(Mutex::new(conn)))
    }

    fn lookup(
        &self,
        source: Source,
        query: &Query,
        force_refresh: bool,
        fetch: impl FnOnce() -> Result<Value>,
    ) -> Result<CatalogResults> {
        if !force_refresh
            && let Some(response) = self.get(source, query)
            && let Ok(results) = CatalogResults::parse(source, response)
        {
            return Ok(results);
        }
        let response = match fetch() {
            Err(error) if force_refresh && request_not_found(&error) => {
                self.remove(source, query);
                return Ok(CatalogResults::NotFound);
            }
            result => result?,
        };
        let results = CatalogResults::parse(source, response.clone())?;
        let saved = results.cacheable() && self.put(source, query, &response);
        if force_refresh && !saved {
            self.remove(source, query);
        }
        Ok(results)
    }

    fn remove(&self, source: Source, query: &Query) {
        if let Ok(key) = serde_json::to_string(query) {
            let _ = self.0.lock().unwrap().execute(
                "DELETE FROM responses WHERE source = ?1 AND query = ?2",
                rusqlite::params![source.name(), key],
            );
        }
    }

    fn get(&self, source: Source, query: &Query) -> Option<Value> {
        let key = serde_json::to_string(query).ok()?;
        let response: String = self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT response FROM responses
             WHERE source = ?1 AND query = ?2 AND stored_at > unixepoch() - 604800",
                rusqlite::params![source.name(), key],
                |row| row.get(0),
            )
            .ok()?;
        serde_json::from_str(&response).ok()
    }

    fn put(&self, source: Source, query: &Query, response: &Value) -> bool {
        let (Ok(key), Ok(response)) = (
            serde_json::to_string(query),
            serde_json::to_string(response),
        ) else {
            return false;
        };
        if response.len() > 64 * 1024 {
            return false;
        }
        self.write(source, &key, &response).is_ok()
    }

    fn write(&self, source: Source, key: &str, response: &str) -> rusqlite::Result<()> {
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO responses VALUES (?1, ?2, ?3, unixepoch())
             ON CONFLICT(source, query) DO UPDATE SET response = excluded.response, stored_at = excluded.stored_at",
            rusqlite::params![source.name(), key, response],
        )?;
        tx.execute(
            "DELETE FROM responses WHERE rowid IN (
                SELECT rowid FROM responses ORDER BY stored_at DESC, rowid DESC LIMIT -1 OFFSET 2048
            )",
            [],
        )?;
        tx.commit()
    }
}

fn itunes_album(
    client: &Client,
    album: &str,
    seed_title: &str,
    seed_artist: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Value> {
    let response = Source::Itunes.text_search(client, seed_title, seed_artist, "25", &cancelled)?;
    let Some(id) = itunes_album_id(&response, album, seed_title, seed_artist)? else {
        return Ok(serde_json::json!({"results":[]}));
    };
    let mut response = Source::Itunes.fetch(
        client.get("https://itunes.apple.com/lookup").query(&[
            ("id", id.to_string().as_str()),
            ("entity", "song"),
            ("limit", "200"),
        ]),
        cancelled,
    )?;
    let tracks = response["results"]
        .as_array_mut()
        .context("Unexpected iTunes album tracks response")?;
    tracks.retain(|track| {
        track["collectionId"].as_u64() == Some(id)
            && track["wrapperType"] == "track"
            && track["kind"] == "song"
    });
    for track in tracks {
        if let Some(fields) = track.as_object_mut() {
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "trackName"
                        | "artistName"
                        | "collectionName"
                        | "primaryGenreName"
                        | "trackNumber"
                        | "discNumber"
                )
            });
        }
    }
    Ok(response)
}

fn itunes_album_id(
    response: &Value,
    album: &str,
    title: &str,
    artist: &str,
) -> Result<Option<u64>> {
    let tracks = response["results"]
        .as_array()
        .context("Unexpected iTunes track search response")?;
    let mut matches = tracks.iter().filter_map(|track| {
        let matches = |key, value| string(track, key).is_some_and(|name| equal(name, value));
        (matches("collectionName", album)
            && matches("trackName", title)
            && matches("artistName", artist))
        .then(|| track["collectionId"].as_u64())
        .flatten()
    });
    let Some(id) = matches.next() else {
        return Ok(None);
    };
    Ok(matches.all(|other| other == id).then_some(id))
}

#[derive(Clone, PartialEq, Eq, Hash, serde::Serialize)]
enum Query {
    Recording(String),
    Text {
        title: String,
        artist: String,
    },
    Album {
        album: String,
        seed_title: String,
        seed_artist: String,
    },
}

type AlbumKey = (String, String);

fn album_key(tags: &Tags) -> Option<AlbumKey> {
    fallback_terms(tags)?;
    let title = single(tags, "album").filter(|title| title.len() <= 200)?;
    let artist = single(tags, "album_artist").or_else(|| single(tags, "artist"))?;
    (artist.len() <= 200).then(|| (title.to_lowercase(), artist.to_lowercase()))
}

fn album_queries(files: &[FileSnapshot]) -> HashMap<AlbumKey, Query> {
    let mut groups = HashMap::new();
    for file in files {
        if let Some(key) = album_key(&file.tags)
            && let Some(seed) = fallback_terms(&file.tags)
        {
            let (count, first_seed) = groups.entry(key).or_insert((0, seed));
            *count += 1;
            *first_seed = (*first_seed).min(seed);
        }
    }
    groups
        .into_iter()
        .filter_map(|(key, (count, (title, artist)))| {
            let query = Query::Album {
                album: key.0.clone(),
                seed_title: title.to_owned(),
                seed_artist: artist.to_owned(),
            };
            (count >= 3).then_some((key, query))
        })
        .collect()
}

impl Query {
    fn for_track(source: Source, tags: &Tags) -> Option<Self> {
        if source == Source::MusicBrainz {
            return Some(Self::Recording(Lookup::from_tags(tags)?.query()));
        }
        let (title, artist) = fallback_terms(tags)?;
        Some(Self::Text {
            title: title.into(),
            artist: artist.into(),
        })
    }
}

type CachedResponse = Arc<OnceLock<Option<CatalogResults>>>;

pub enum LookupProgress {
    Message(String),
    TracksChecked { completed: usize, total: usize },
}

enum CatalogProgress {
    TrackFinished,
    Notice(String),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TrackSearch {
    InsufficientTags,
    NoResponse,
    NoMatch,
    Matched,
}

fn request_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        == Some(reqwest::StatusCode::NOT_FOUND)
}

fn request_can_fail_individually(error: &anyhow::Error) -> bool {
    error.is::<std::io::Error>()
        || error.downcast_ref::<reqwest::Error>().is_some_and(|error| {
            error.is_timeout()
                || error.is_connect()
                || error.status().is_some_and(|status| {
                    status.is_server_error() && status != reqwest::StatusCode::SERVICE_UNAVAILABLE
                })
        })
}

struct CatalogStage {
    source: Source,
    cache: Mutex<HashMap<Query, CachedResponse>>,
    failure: OnceLock<String>,
    request_errors: AtomicUsize,
    first_request_error: OnceLock<String>,
    proposals: Mutex<Vec<(usize, Proposal)>>,
}

impl CatalogStage {
    fn check(
        source: Source,
        query: Query,
        fetch: &impl Fn(Source, &Query, &(dyn Fn() -> bool + Sync)) -> Result<CatalogResults>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Self {
        let stage = Self {
            source,
            cache: Mutex::new(HashMap::new()),
            failure: OnceLock::new(),
            request_errors: AtomicUsize::new(0),
            first_request_error: OnceLock::new(),
            proposals: Mutex::new(Vec::new()),
        };
        match fetch(source, &query, cancelled) {
            Ok(response) => {
                stage
                    .cache
                    .lock()
                    .unwrap()
                    .insert(query, Arc::new(OnceLock::from(Some(response))));
            }
            Err(error) => {
                stage.fail(error);
            }
        }
        stage
    }

    fn fail(&self, error: anyhow::Error) -> Option<&str> {
        let message = format!("{} unavailable: {error:#}", self.source.name());
        self.failure.set(message).ok()?;
        self.failure.get().map(String::as_str)
    }

    // A match may supply no changes, in which case the track can still try the next source.
    fn process(
        &self,
        file: &FileSnapshot,
        albums: &HashMap<AlbumKey, Query>,
        replace: bool,
        fetch: &impl Fn(Source, &Query, &(dyn Fn() -> bool + Sync)) -> Result<CatalogResults>,
        cancelled: &(dyn Fn() -> bool + Sync),
        progress: &mpsc::Sender<CatalogProgress>,
    ) -> (TrackSearch, Option<Proposal>) {
        let Some(lookup) = Lookup::from_tags(&file.tags) else {
            return (TrackSearch::NoResponse, None);
        };
        let album = if self.source == Source::Itunes {
            album_key(&file.tags)
                .and_then(|key| albums.get(&key))
                .cloned()
        } else {
            None
        };
        let mut status = TrackSearch::NoResponse;
        for query in album
            .into_iter()
            .chain(Query::for_track(self.source, &file.tags))
        {
            let response = self.response(&query, fetch, cancelled, progress);
            let Some(results) = response
                .as_ref()
                .and_then(|entry| entry.get())
                .and_then(Option::as_ref)
            else {
                continue;
            };
            if let Some(tags) = results.matched_tags(&lookup, &file.tags) {
                return (TrackSearch::Matched, proposal(file, tags, replace));
            }
            if !matches!(query, Query::Album { .. }) {
                status = TrackSearch::NoMatch;
            }
        }
        (status, None)
    }

    fn response(
        &self,
        query: &Query,
        fetch: &impl Fn(Source, &Query, &(dyn Fn() -> bool + Sync)) -> Result<CatalogResults>,
        cancelled: &(dyn Fn() -> bool + Sync),
        progress: &mpsc::Sender<CatalogProgress>,
    ) -> Option<CachedResponse> {
        if cancelled() || self.failure.get().is_some() {
            return None;
        }
        let response = {
            let mut cache = self.cache.lock().unwrap();
            if !cache.contains_key(query) && cache.len() >= 32 {
                // Keep requests that workers are still using, including pending ones.
                cache.retain(|_, response| Arc::strong_count(response) > 1);
            }
            Arc::clone(cache.entry(query.clone()).or_default())
        };
        let stopped = || cancelled() || self.failure.get().is_some();
        response.get_or_init(|| {
            if stopped() {
                return None;
            }
            match fetch(self.source, query, &stopped) {
                Ok(response) => Some(response),
                Err(error) => {
                    if !stopped() {
                        if request_can_fail_individually(&error) {
                            self.request_errors.fetch_add(1, Ordering::Relaxed);
                            let _ = self.first_request_error.set(format!("{error:#}"));
                        } else if let Some(message) = self.fail(error) {
                            let _ = progress.send(CatalogProgress::Notice(message.to_owned()));
                        }
                    }
                    None
                }
            }
        });
        Some(response)
    }
}

fn rate_wait_message(source: Source, wait: Duration) -> String {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() != 0);
    format!(
        "Waiting for {} search budget · next request in {seconds}s",
        source.name()
    )
}

fn run_catalogs(
    files: &[FileSnapshot],
    sources: &[Source],
    replace: bool,
    cancelled: impl Fn() -> bool + Sync,
    keep_partial: impl Fn() -> bool,
    progress: impl Fn(LookupProgress),
    lookup: impl Fn(Source, &Query, &(dyn Fn() -> bool + Sync)) -> Result<CatalogResults> + Sync,
) -> Result<ProducerOutput> {
    let fetch = |source, query: &Query, cancelled: &(dyn Fn() -> bool + Sync)| {
        ensure!(!cancelled(), "Online tag lookup cancelled");
        match lookup(source, query, cancelled) {
            Err(error) if request_not_found(&error) => Ok(CatalogResults::NotFound),
            result => result,
        }
    };
    if cancelled() && keep_partial() {
        return Ok(ProducerOutput::default());
    }
    ensure!(!cancelled(), "Online tag lookup cancelled");
    let albums = if sources.contains(&Source::Itunes) {
        album_queries(files)
    } else {
        HashMap::new()
    };
    let checks: Vec<_> = sources
        .iter()
        .copied()
        .filter_map(|source| {
            files
                .iter()
                .find_map(|file| {
                    if source == Source::Itunes
                        && let Some(album) = album_key(&file.tags)
                            .and_then(|key| albums.get(&key))
                            .cloned()
                    {
                        return Some(album);
                    }
                    Query::for_track(source, &file.tags)
                })
                .map(|query| (source, query))
        })
        .collect();
    if !checks.is_empty() {
        progress(LookupProgress::Message(
            "Checking online tag catalogs".into(),
        ));
        for &(source, _) in &checks {
            if let Some(wait) = source.rate_wait(false) {
                progress(LookupProgress::Message(rate_wait_message(source, wait)));
            }
        }
    }
    // Probe each source with a real lookup, which its stage can then reuse.
    let stages = thread::scope(|scope| {
        let workers: Vec<_> = checks
            .into_iter()
            .map(|(source, query)| {
                let fetch = &fetch;
                let cancelled = &cancelled;
                scope.spawn(move || CatalogStage::check(source, query, fetch, cancelled))
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("Catalog check panicked"))
            .collect::<Vec<_>>()
    });
    if cancelled() && keep_partial() {
        return Ok(ProducerOutput::default());
    }
    ensure!(!cancelled(), "Online tag lookup cancelled");
    let (failed, active): (Vec<_>, Vec<_>) = stages
        .into_iter()
        .partition(|stage| stage.failure.get().is_some());
    let mut failures: Vec<_> = failed
        .into_iter()
        .filter_map(|stage| stage.failure.into_inner())
        .collect();
    for message in &failures {
        progress(LookupProgress::Message(message.clone()));
    }
    ensure!(
        !active.is_empty() || failures.is_empty(),
        "Online tag lookup failed. {}",
        failures.join(". ")
    );

    let active_sources: Vec<_> = active.iter().map(|stage| stage.source).collect();
    let (stages, outcomes) = thread::scope(|scope| {
        let (progress_tx, progress_rx) = mpsc::channel();
        let (first, mut remaining) = mpsc::channel();
        let mut workers = Vec::new();
        let last_stage = active.len().saturating_sub(1);
        for (stage_index, stage) in active.into_iter().enumerate() {
            let input = Mutex::new(remaining);
            let (next, output) = mpsc::channel();
            remaining = output;
            let messages = progress_tx.clone();
            let fetch = &fetch;
            let cancelled = &cancelled;
            let albums = &albums;
            workers.push(scope.spawn(move || {
                thread::scope(|scope| {
                    for _ in 0..REQUESTS_PER_CATALOG.min(files.len()) {
                        let (input, next, stage, messages) = (&input, &next, &stage, &messages);
                        scope.spawn(move || {
                            while !cancelled() {
                                let received = input.lock().unwrap().recv();
                                let Ok((index, previous)) = received else {
                                    break;
                                };
                                let (status, proposal) = if previous
                                    != TrackSearch::InsufficientTags
                                    && stage.failure.get().is_none()
                                {
                                    stage.process(
                                        &files[index],
                                        albums,
                                        replace,
                                        fetch,
                                        cancelled,
                                        messages,
                                    )
                                } else {
                                    (previous, None)
                                };
                                if let Some(proposal) = proposal {
                                    stage.proposals.lock().unwrap().push((index, proposal));
                                    let _ = messages.send(CatalogProgress::TrackFinished);
                                } else {
                                    if stage_index == last_stage {
                                        let _ = messages.send(CatalogProgress::TrackFinished);
                                    }
                                    if next.send((index, previous.max(status))).is_err() {
                                        break;
                                    }
                                }
                            }
                        });
                    }
                });
                stage
            }));
        }
        for (index, file) in files.iter().enumerate() {
            if cancelled() {
                break;
            }
            let state = if sources.iter().any(|source| match source {
                Source::MusicBrainz => Lookup::from_tags(&file.tags).is_some(),
                Source::Itunes | Source::Deezer => fallback_terms(&file.tags).is_some(),
            }) {
                TrackSearch::NoResponse
            } else {
                TrackSearch::InsufficientTags
            };
            if first.send((index, state)).is_err() {
                break;
            }
        }
        drop(first);
        drop(progress_tx);
        // Report worker activity from the caller's thread.
        let mut finished = 0;
        loop {
            match progress_rx.recv_timeout(Duration::from_secs(3)) {
                Ok(CatalogProgress::TrackFinished) => {
                    finished += 1;
                    progress(LookupProgress::TracksChecked {
                        completed: finished,
                        total: files.len(),
                    });
                }
                Ok(CatalogProgress::Notice(message)) => progress(LookupProgress::Message(message)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    for &source in &active_sources {
                        if let Some(wait) = source.rate_wait(true) {
                            progress(LookupProgress::Message(format!(
                                "Checked {finished} of {} tracks · {}",
                                files.len(),
                                rate_wait_message(source, wait)
                            )));
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let stages = workers
            .into_iter()
            .map(|worker| worker.join().expect("Catalog stage panicked"))
            .collect::<Vec<_>>();
        let mut outcomes = [0; 4];
        for (_, status) in remaining {
            outcomes[status as usize] += 1;
        }
        (stages, outcomes)
    });
    ensure!(
        !cancelled() || keep_partial(),
        "Online tag lookup cancelled"
    );
    let mut proposals_by_source = [0; 3];
    let mut proposals = Vec::new();
    for stage in stages {
        failures.extend(stage.failure.into_inner());
        if let Some(error) = stage.first_request_error.into_inner() {
            let count = stage.request_errors.into_inner();
            failures.push(format!(
                "{} could not complete {count} lookups: {error}",
                stage.source.name()
            ));
        }
        let stage_proposals = stage.proposals.into_inner().unwrap();
        proposals_by_source[stage.source as usize] = stage_proposals.len();
        proposals.extend(stage_proposals);
    }
    proposals.sort_unstable_by_key(|(index, _)| *index);
    let mut output = ProducerOutput {
        proposals: proposals
            .into_iter()
            .map(|(_, proposal)| proposal)
            .collect(),
        ..ProducerOutput::default()
    };
    output
        .diagnostics
        .extend(failures.into_iter().map(|message| Diagnostic {
            severity: Severity::Warning,
            message,
            placement: None,
        }));
    for source in [Source::Itunes, Source::Deezer] {
        let count = proposals_by_source[source as usize];
        if count > 0 {
            output.diagnostics.push(Diagnostic {
                severity: Severity::Info,
                message: format!("{} supplied tags for {count} tracks.", source.name()),
                placement: None,
            });
        }
    }
    for (status, reason) in [
        (
            TrackSearch::InsufficientTags,
            "insufficient identifying tags for the selected catalogs",
        ),
        (
            TrackSearch::NoMatch,
            "no unambiguous match in the catalogs that responded",
        ),
        (
            TrackSearch::NoResponse,
            "no usable response from any eligible catalog",
        ),
    ] {
        let count = outcomes[status as usize];
        if count > 0 {
            let tracks = if count == 1 { "track" } else { "tracks" };
            output.diagnostics.push(Diagnostic {
                severity: Severity::Info,
                message: format!("Skipped {count} {tracks}: {reason}."),
                placement: None,
            });
        }
    }
    let unfinished = files
        .len()
        .saturating_sub(outcomes.iter().sum::<usize>() + output.proposals.len());
    if unfinished > 0 && cancelled() {
        output.diagnostics.push(Diagnostic {
            severity: Severity::Info,
            message: format!("Stopped before finishing {unfinished} track lookups."),
            placement: None,
        });
    }
    Ok(output)
}

fn fallback_terms(tags: &Tags) -> Option<(&str, &str)> {
    let title = single(tags, "title")?;
    let artist = single(tags, "artist")?;
    (title.len() <= 200 && artist.len() <= 200).then_some((title, artist))
}

enum CatalogResults {
    NotFound,
    MusicBrainz(SearchResults),
    Fallback { source: Source, items: Vec<Value> },
}

impl CatalogResults {
    fn parse(source: Source, mut response: Value) -> Result<Self> {
        if source == Source::MusicBrainz {
            return Ok(Self::MusicBrainz(SearchResults::parse(response)?));
        }
        let key = if source == Source::Itunes {
            "results"
        } else {
            "data"
        };
        let Value::Array(items) = response[key].take() else {
            anyhow::bail!("Unexpected {} response", source.name());
        };
        let items = if source == Source::Deezer && response["next"].is_string() {
            Vec::new()
        } else {
            items
        };
        Ok(Self::Fallback { source, items })
    }

    fn cacheable(&self) -> bool {
        match self {
            Self::NotFound => false,
            Self::MusicBrainz(results) => results.complete && !results.recordings.is_empty(),
            Self::Fallback { items, .. } => !items.is_empty(),
        }
    }

    fn matched_tags(&self, lookup: &Lookup<'_>, tags: &Tags) -> Option<Tags> {
        match self {
            Self::NotFound => None,
            Self::MusicBrainz(results) => {
                Some(recording_tags(results.unique_match(lookup, tags)?, tags))
            }
            Self::Fallback { source, items } => fallback_tags(*source, items, tags),
        }
    }
}

fn fallback_tags(source: Source, items: &[Value], tags: &Tags) -> Option<Tags> {
    let (title, artist) = fallback_terms(tags)?;
    let album = single(tags, "album");
    if album.is_none() && !missing(tags, "album") {
        return None;
    }
    let itunes = source == Source::Itunes;
    let candidate = unique(items.iter().filter_map(|item| {
        let (candidate_title, candidate_artist, candidate_album) = if itunes {
            (
                string(item, "trackName")?,
                string(item, "artistName")?,
                string(item, "collectionName"),
            )
        } else {
            let title = string(item, "title")?;
            if string(item, "title_version").is_some_and(|version| !title.ends_with(version)) {
                return None;
            }
            (
                title,
                string(&item["artist"], "name")?,
                string(&item["album"], "title"),
            )
        };
        (equal(title, candidate_title)
            && equal(artist, candidate_artist)
            && album.is_none_or(|album| candidate_album.is_some_and(|name| equal(name, album))))
        .then_some((item, candidate_title, candidate_artist, candidate_album))
    }))?;
    let (item, title, artist, album) = candidate;
    let mut result = Tags::from([
        ("title".into(), vec![title.to_owned()]),
        ("artist".into(), vec![artist.to_owned()]),
    ]);
    if let Some(album) = album {
        result.insert("album".into(), vec![album.to_owned()]);
    }
    if itunes {
        if let Some(genre) = string(item, "primaryGenreName") {
            result.insert("genre".into(), vec![genre.to_owned()]);
        }
        for (field, key) in [("track", "trackNumber"), ("disc", "discNumber")] {
            if let Some(number) = item[key]
                .as_u64()
                .filter(|number| (1..=u64::from(u16::MAX)).contains(number))
            {
                result.insert(field.into(), vec![number.to_string()]);
            }
        }
    }
    Some(result)
}

enum Lookup<'a> {
    Isrc(String),
    Text {
        title: &'a str,
        artists: &'a [String],
    },
}

impl<'a> Lookup<'a> {
    fn from_tags(tags: &'a Tags) -> Option<Self> {
        if let Some(isrc) = single(tags, "isrc").and_then(normalize_isrc) {
            return Some(Self::Isrc(isrc));
        }
        let title = single(tags, "title").filter(|title| title.len() <= 200)?;
        let artists = tags.get("artist")?;
        (!artists.is_empty()
            && artists.iter().all(|artist| !artist.trim().is_empty())
            && artists.iter().map(String::len).sum::<usize>() <= 200)
            .then_some(Self::Text { title, artists })
    }

    fn query(&self) -> String {
        match self {
            Self::Isrc(isrc) => format!("isrc:{isrc}"),
            Self::Text { title, artists } => text_query(title, artists[0].trim()),
        }
    }

    fn matches(&self, recording: &Value) -> bool {
        match self {
            Self::Isrc(expected) => isrcs(recording).any(|isrc| isrc == *expected),
            Self::Text { title, artists } => {
                let credits = credits(recording);
                let names = artist_names(recording);
                let matched_artist = if let [artist] = *artists {
                    let joined = credits
                        .iter()
                        .filter_map(|credit| {
                            Some(format!(
                                "{}{}",
                                string(credit, "name")?,
                                credit["joinphrase"].as_str().unwrap_or("")
                            ))
                        })
                        .collect::<String>();
                    equal(artist, &joined)
                } else {
                    names.len() == artists.len()
                        && names.iter().zip(*artists).all(|(a, b)| equal(a, b))
                };
                string(recording, "title").is_some_and(|candidate| equal(title, candidate))
                    && matched_artist
            }
        }
    }
}

struct SearchResults {
    recordings: Vec<Value>,
    complete: bool,
}

impl SearchResults {
    fn parse(mut response: Value) -> Result<Self> {
        let count = response["count"]
            .as_u64()
            .context("MusicBrainz response is missing its result count")?;
        let Value::Array(recordings) = response["recordings"].take() else {
            anyhow::bail!("MusicBrainz response is missing recordings");
        };
        Ok(Self {
            complete: count == recordings.len() as u64,
            recordings,
        })
    }

    fn unique_match(&self, lookup: &Lookup<'_>, tags: &Tags) -> Option<&Value> {
        if !self.complete {
            return None;
        }
        let matches = || {
            self.recordings
                .iter()
                .filter(|recording| lookup.matches(recording))
        };
        if let Some(recording) = unique(matches()) {
            return Some(recording);
        }
        if matches!(lookup, Lookup::Text { .. }) {
            let album = single(tags, "album")?;
            return unique(matches().filter(|recording| {
                releases(recording)
                    .iter()
                    .any(|release| has_title(release, album))
            }));
        }
        None
    }
}

fn recording_tags(recording: &Value, existing: &Tags) -> Tags {
    let mut tags = Tags::new();
    let mut set = |field: &str, values: Vec<String>| {
        if !values.is_empty() {
            tags.insert(field.to_owned(), values);
        }
    };
    set("title", strings(recording, "title"));
    set("artist", artist_names(recording));
    if let Some(isrc) = unique(isrcs(recording)) {
        set("isrc", vec![isrc]);
    }
    let album = single(existing, "album");
    let release = unique(releases(recording).iter().filter(|release| {
        missing(existing, "album") || album.is_some_and(|album| has_title(release, album))
    }));
    if let Some(release) = release {
        set("album", strings(release, "title"));
        set("album_artist", artist_names(release));
        set("release_date", strings(release, "date"));
        set("release_country", strings(release, "country"));
    }
    tags
}

fn proposal(file: &FileSnapshot, mut tags: Tags, replace: bool) -> Option<Proposal> {
    tags.retain(|field, values| {
        file.tags.get(field) != Some(values) && (replace || missing(&file.tags, field))
    });
    (!tags.is_empty()).then_some(Proposal {
        target: ProposalTarget::File {
            id: file.id.clone(),
        },
        kind: OperationKind::UpdateTags { tags },
    })
}

fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

fn missing(tags: &Tags, field: &str) -> bool {
    tags.get(field)
        .is_none_or(|values| values.iter().all(|value| value.trim().is_empty()))
}

fn single<'a>(tags: &'a Tags, field: &str) -> Option<&'a str> {
    let [value] = tags.get(field)?.as_slice() else {
        return None;
    };
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn equal(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn has_title(value: &Value, title: &str) -> bool {
    string(value, "title").is_some_and(|candidate| equal(candidate, title))
}

fn normalize_isrc(value: &str) -> Option<String> {
    let plain = value.replace('-', "").to_ascii_uppercase();
    match plain.as_bytes() {
        [a, b, c, d, e, digits @ ..]
            if digits.len() == 7
                && a.is_ascii_uppercase()
                && b.is_ascii_uppercase()
                && [c, d, e].iter().all(|ch| ch.is_ascii_alphanumeric())
                && digits.iter().all(u8::is_ascii_digit) =>
        {
            Some(plain)
        }
        _ => None,
    }
}

fn isrcs(recording: &Value) -> impl Iterator<Item = String> {
    array(recording, "isrcs")
        .iter()
        .filter_map(Value::as_str)
        .filter_map(normalize_isrc)
}

fn releases(recording: &Value) -> &[Value] {
    array(recording, "releases")
}

fn credits(recording: &Value) -> &[Value] {
    array(recording, "artist-credit")
}

fn artist_names(recording: &Value) -> Vec<String> {
    credits(recording)
        .iter()
        .map(|credit| string(credit, "name").map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty() && !text.contains('\0')).then_some(text)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    string(value, key).map(str::to_owned).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn recording() -> Value {
        json!({
            "title": "Example",
            "artist-credit": [{"name": "Artist One", "joinphrase": " feat. "}, {"name": "Artist Two"}],
            "isrcs": ["USAAA0100001"],
            "releases": [{
                "title": "Album",
                "artist-credit": [{"name": "Album Artist"}],
                "date": "2001-01-01",
                "country": "US"
            }]
        })
    }

    fn run_fixture(tags: Tags, recordings: Vec<Value>, count: usize, replace: bool) -> Tags {
        let response =
            SearchResults::parse(json!({"count": count, "recordings": recordings})).unwrap();
        let lookup = Lookup::from_tags(&tags).unwrap();
        let Some(recording) = response.unique_match(&lookup, &tags) else {
            return Tags::new();
        };
        let file = FileSnapshot {
            id: "track".into(),
            path: "track.mp3".into(),
            tags,
        };
        let Some(Proposal {
            kind: OperationKind::UpdateTags { tags },
            ..
        }) = proposal(&file, recording_tags(recording, &file.tags), replace)
        else {
            return Tags::new();
        };
        tags
    }

    #[test]
    fn fills_from_isrc_and_only_corrects_existing_tags_when_enabled() {
        let tags = [
            ("isrc".into(), vec!["us-aaa-01-00001".into()]),
            ("title".into(), vec!["Wrong Title".into()]),
        ]
        .into();
        let filled = run_fixture(Tags::clone(&tags), vec![recording()], 1, false);
        assert!(!filled.contains_key("title"));
        assert!(!filled.contains_key("isrc"));
        assert_eq!(filled["artist"], ["Artist One", "Artist Two"]);
        assert_eq!(filled["album_artist"], ["Album Artist"]);

        let corrected = run_fixture(tags, vec![recording()], 1, true);
        assert_eq!(corrected["title"], ["Example"]);
    }

    #[test]
    fn text_matching_skips_ambiguous_recordings_and_incomplete_searches() {
        let tags = Tags::from([
            ("title".into(), vec!["example".into()]),
            ("artist".into(), vec!["Artist One feat. Artist Two".into()]),
        ]);
        assert_eq!(
            run_fixture(tags.clone(), vec![recording()], 1, false)["album"],
            ["Album"]
        );
        assert!(run_fixture(tags.clone(), vec![recording(), recording()], 2, false).is_empty());
        assert!(run_fixture(tags, vec![recording()], 26, true).is_empty());
    }

    #[test]
    fn release_fields_require_a_unique_edition() {
        let mut recording = recording();
        recording["releases"].as_array_mut().unwrap().push(json!({
            "title": "Album", "date": "2002-01-01", "country": "GB"
        }));
        let tags = Tags::from([
            ("isrc".into(), vec!["USAAA0100001".into()]),
            ("album".into(), vec!["Album".into()]),
        ]);
        let filled = run_fixture(tags, vec![recording], 1, true);
        assert_eq!(filled["title"], ["Example"]);
        assert!(!filled.contains_key("release_date"));
        assert!(!filled.contains_key("release_country"));
    }
    #[test]
    fn fallback_matches_title_artist_and_album_before_proposing() {
        let tags = Tags::from([
            ("title".into(), vec!["Example".into()]),
            ("artist".into(), vec!["Artist".into()]),
            ("album".into(), vec!["Album".into()]),
        ]);
        let itunes = json!([
            {"trackName":"Example","artistName":"Artist","collectionName":"Other","trackNumber":8},
            {"trackName":"Example","artistName":"Artist","collectionName":"Album","trackNumber":2}
        ]);
        let mut items = itunes.as_array().unwrap().clone();
        assert_eq!(
            fallback_tags(Source::Itunes, &items, &tags).unwrap()["track"],
            ["2"]
        );
        items.push(items[1].clone());
        assert!(fallback_tags(Source::Itunes, &items, &tags).is_none());

        let deezer = json!([
            {"title":"Example","title_version":"Live","artist":{"name":"Artist"},"album":{"title":"Album"}},
            {"title":"Example","artist":{"name":"Artist"},"album":{"title":"Album"}}
        ]);
        assert_eq!(
            fallback_tags(Source::Deezer, deezer.as_array().unwrap(), &tags).unwrap()["album"],
            ["Album"]
        );
    }
    #[test]
    fn checks_catalogs_concurrently_and_pipelines_only_healthy_fallbacks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let files = ["First", "Second", "Third"].map(|title| FileSnapshot {
            id: title.to_owned(),
            path: format!("{title}.mp3"),
            tags: Tags::from([
                ("title".into(), vec![title.to_owned()]),
                ("artist".into(), vec!["Artist".into()]),
            ]),
        });
        let (probe_ready, probe_started) = mpsc::channel();
        let (fallback_ready, fallback_started) = mpsc::channel();
        let probe_started = Mutex::new(probe_started);
        let fallback_started = Mutex::new(fallback_started);
        let deezer_requests = AtomicUsize::new(0);
        let output = run_catalogs(&files, &Source::ALL, false, || false, || false, |_| {}, |source, query, _| {
            let response = match (source, query) {
                (Source::MusicBrainz, Query::Recording(query)) => {
                    if query.contains("First") {
                        probe_started.lock().unwrap().recv_timeout(Duration::from_secs(2))?;
                    }
                    if query.contains("Third") {
                        fallback_started.lock().unwrap().recv_timeout(Duration::from_secs(2))?;
                        json!({"count":1,"recordings":[{
                            "title":"Third", "artist-credit":[{"name":"Artist"}],
                            "releases":[{"title":"MusicBrainz Album"}]
                        }]})
                    } else {
                        json!({"count":0,"recordings":[]})
                    }
                }
                (Source::Itunes, Query::Text {title, ..}) if title == "First" => {
                    probe_ready.send(())?;
                    json!({"results":[]})
                }
                (Source::Itunes, Query::Text {title, ..}) if title == "Second" => {
                    fallback_ready.send(())?;
                    json!({"results":[{"trackName":"Second","artistName":"Artist","collectionName":"iTunes Album"}]})
                }
                (Source::Deezer, _) => {
                    deezer_requests.fetch_add(1, Ordering::Relaxed);
                    anyhow::bail!("server offline");
                }
                _ => anyhow::bail!("Unexpected catalog request"),
            };
            CatalogResults::parse(source, response)
        }).unwrap();

        assert_eq!(deezer_requests.load(Ordering::Relaxed), 1);
        assert_eq!(output.proposals.len(), 2);
        for (proposal, expected) in output.proposals.iter().zip(["Second", "Third"]) {
            assert!(matches!(&proposal.target, ProposalTarget::File { id } if id == expected));
        }
        assert!(
            output
                .diagnostics
                .iter()
                .any(|item| item.message.contains("Deezer unavailable"))
        );
        assert!(
            !output
                .diagnostics
                .iter()
                .any(|item| item.message.contains("MusicBrainz unavailable"))
        );
    }
    #[test]
    fn source_argument_selects_catalogs_and_sets_priority() {
        let arguments = Arguments::from([(
            SOURCES.to_owned(),
            ArgumentValue::MultiSelect(vec!["Deezer".to_owned(), "MusicBrainz".to_owned()]),
        )]);
        let sources = selected_sources(&arguments).unwrap();
        assert_eq!(sources, [Source::Deezer, Source::MusicBrainz]);

        let files = [FileSnapshot {
            id: "example".into(),
            path: "example.mp3".into(),
            tags: Tags::from([
                ("title".into(), vec!["Example".into()]),
                ("artist".into(), vec!["Artist".into()]),
            ]),
        }];
        let seen = Mutex::new(Vec::new());
        let result = run_catalogs(&files, &sources, false, || false, || false, |_| {}, |source, _, _| {
            seen.lock().unwrap().push(source);
            let response = match source {
                Source::Deezer => json!({"data":[
                    {"title":"Example","artist":{"name":"Artist"},"album":{"title":"Deezer Album"}}
                ]}),
                Source::MusicBrainz => json!({"count":1,"recordings":[
                    {"title":"Example","artist-credit":[{"name":"Artist"}],"releases":[{"title":"MusicBrainz Album"}]}
                ]}),
                Source::Itunes => anyhow::bail!("Disabled source was queried"),
            };
            CatalogResults::parse(source, response)
        }).unwrap();
        let calls = seen.into_inner().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(!calls.contains(&Source::Itunes));
        let [
            Proposal {
                kind: OperationKind::UpdateTags { tags },
                ..
            },
        ] = result.proposals.as_slice()
        else {
            panic!("Expected one tag update");
        };
        assert_eq!(tags["album"], ["Deezer Album"]);
    }
    #[test]
    fn overlaps_requests_to_one_catalog_and_shares_duplicate_lookups() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let files = [
            ("probe", "First"),
            ("a", "Second"),
            ("b", "Third"),
            ("duplicate", "Second"),
        ]
        .map(|(id, title)| FileSnapshot {
            id: id.into(),
            path: format!("{id}.mp3"),
            tags: Tags::from([
                ("title".into(), vec![title.to_owned()]),
                ("artist".into(), vec!["Artist".into()]),
            ]),
        });
        let (third_started, third_request) = mpsc::channel();
        let (second_started, second_request) = mpsc::channel();
        let third_request = Mutex::new(third_request);
        let second_request = Mutex::new(second_request);
        let second_calls = AtomicUsize::new(0);
        let output = run_catalogs(&files, &[Source::MusicBrainz], false, || false, || false, |_| {}, |source, query, _| {
            let Query::Recording(query) = query else {
                anyhow::bail!("Unexpected catalog request");
            };
            let title = if query.contains("Second") {
                second_calls.fetch_add(1, Ordering::Relaxed);
                second_started.send(())?;
                third_request.lock().unwrap().recv_timeout(Duration::from_secs(2))?;
                "Second"
            } else if query.contains("Third") {
                third_started.send(())?;
                second_request.lock().unwrap().recv_timeout(Duration::from_secs(2))?;
                "Third"
            } else {
                "First"
            };
            CatalogResults::parse(source, json!({
                "count":1,"recordings":[{
                    "title":title,"artist-credit":[{"name":"Artist"}],"releases":[{"title":"Album"}]
                }]
            }))
        }).unwrap();
        assert_eq!(second_calls.load(Ordering::Relaxed), 1);
        assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
        assert_eq!(output.proposals.len(), 4);
        for (proposal, file) in output.proposals.iter().zip(&files) {
            assert!(matches!(&proposal.target, ProposalTarget::File { id } if id == &file.id));
        }
    }
    #[test]
    fn refills_workers_past_ten_and_continues_after_one_request_times_out() {
        let files: Vec<_> = (0..25)
            .map(|index| FileSnapshot {
                id: index.to_string(),
                path: format!("{index}.mp3"),
                tags: Tags::from([
                    ("title".into(), vec![index.to_string()]),
                    ("artist".into(), vec!["Artist".into()]),
                ]),
            })
            .collect();
        let (later_started, later_request) = mpsc::channel();
        let later_request = Mutex::new(later_request);
        let messages = std::cell::RefCell::new(Vec::new());
        let output = run_catalogs(
            &files, &[Source::Itunes], false, || false, || false,
            |event| match event {
                LookupProgress::Message(message) => messages.borrow_mut().push(message),
                LookupProgress::TracksChecked { completed, total } => messages.borrow_mut().push(format!("Checked {completed} of {total} tracks")),
            },
            |source, query, _| {
                let Query::Text { title, .. } = query else {
                    anyhow::bail!("Unexpected catalog request");
                };
                match title.as_str() {
                    "1" => later_request.lock().unwrap().recv_timeout(Duration::from_secs(5))?,
                    "2" => return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "test timeout").into()),
                    "22" => later_started.send(())?,
                    _ => {}
                }
                CatalogResults::parse(source, json!({
                    "results":[{"trackName":title,"artistName":"Artist","collectionName":"Album"}]
                }))
            }
        ).unwrap();

        let ids: Vec<_> = output
            .proposals
            .iter()
            .map(|proposal| {
                let ProposalTarget::File { id } = &proposal.target else {
                    panic!("Expected a track target");
                };
                id.as_str()
            })
            .collect();
        assert_eq!(
            ids,
            files
                .iter()
                .filter(|file| file.id != "2")
                .map(|file| file.id.as_str())
                .collect::<Vec<_>>()
        );
        assert!(output.diagnostics.iter().any(|notice| {
            notice
                .message
                .contains("iTunes could not complete 1 lookups")
        }));
        let expected: Vec<_> = (1..=25)
            .map(|finished| format!("Checked {finished} of 25 tracks"))
            .collect();
        assert_eq!(&messages.into_inner()[1..], expected);
    }
    #[test]
    fn rolling_budget_reopens_as_request_starts_expire() {
        let first = Instant::now();
        let window = Duration::from_secs(60);
        let mut starts = VecDeque::new();
        for _ in 0..10 {
            assert_eq!(reserve_request(&mut starts, first, 20, window), None);
        }
        let later = first + Duration::from_secs(20);
        for _ in 0..10 {
            assert_eq!(reserve_request(&mut starts, later, 20, window), None);
        }
        assert_eq!(
            reserve_request(&mut starts, later, 20, window),
            Some(Duration::from_secs(40))
        );
        for _ in 0..10 {
            assert_eq!(
                reserve_request(&mut starts, first + window, 20, window),
                None
            );
        }
        let wait = reserve_request(&mut starts, first + window, 20, window);
        assert_eq!(wait, Some(Duration::from_secs(20)));
        assert_eq!(
            rate_wait_message(Source::Itunes, wait.unwrap()),
            "Waiting for iTunes search budget · next request in 20s"
        );
    }
    #[test]
    fn album_response_is_shared_and_unmatched_track_uses_its_own_search() {
        let files = ["First", "Second", "Third"].map(|title| FileSnapshot {
            id: title.into(),
            path: format!("{title}.mp3"),
            tags: Tags::from([
                ("title".into(), vec![title.into()]),
                ("artist".into(), vec!["Artist".into()]),
                ("album".into(), vec!["Album".into()]),
            ]),
        });
        let album_calls = AtomicUsize::new(0);
        let track_calls = AtomicUsize::new(0);
        let output = run_catalogs(&files, &[Source::Itunes], false, || false, || false, |_| {}, |source, query, _| {
            let response = match query {
                Query::Album { album, seed_title, seed_artist } => {
                    assert_eq!((album.as_str(), seed_title.as_str(), seed_artist.as_str()), ("album", "First", "Artist"));
                    album_calls.fetch_add(1, Ordering::Relaxed);
                    serde_json::json!({"results":[
                        {"trackName":"First","artistName":"Artist","collectionName":"Album","trackNumber":1},
                        {"trackName":"Second","artistName":"Artist","collectionName":"Album","trackNumber":2}
                    ]})
                }
                Query::Text { title, .. } => {
                    assert_eq!(title, "Third");
                    track_calls.fetch_add(1, Ordering::Relaxed);
                    serde_json::json!({"results":[
                        {"trackName":"Third","artistName":"Artist","collectionName":"Album","trackNumber":3}
                    ]})
                }
                _ => anyhow::bail!("Unexpected recording search"),
            };
            CatalogResults::parse(source, response)
        }).unwrap();
        assert_eq!(output.proposals.len(), 3);
        assert_eq!(album_calls.load(Ordering::Relaxed), 1);
        assert_eq!(track_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn album_id_requires_an_exact_track_and_one_edition() {
        let mut response = serde_json::json!({"results":[
            {"trackName":"Example","artistName":"Artist","collectionName":"Album","collectionId":1},
            {"trackName":"Example","artistName":"Artist","collectionName":"Live Album","collectionId":2},
            {"trackName":"Example","artistName":"Other","collectionName":"Album","collectionId":3}
        ]});
        assert_eq!(
            itunes_album_id(&response, "album", "example", "artist").unwrap(),
            Some(1)
        );
        response["results"].as_array_mut().unwrap().push(serde_json::json!({
            "trackName":"Example","artistName":"Artist","collectionName":"Album","collectionId":4
        }));
        assert_eq!(
            itunes_album_id(&response, "album", "example", "artist").unwrap(),
            None
        );
    }

    #[test]
    fn saved_responses_survive_reopen_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let query = Query::Text {
            title: "Track".into(),
            artist: "Artist".into(),
        };
        let response = serde_json::json!({"results":[{"trackName":"Track"}]});
        let cache = CatalogCache::open(&path).unwrap();
        cache.put(Source::Itunes, &query, &response);
        drop(cache);

        let cache = CatalogCache::open(&path).unwrap();
        assert_eq!(cache.get(Source::Itunes, &query), Some(response));
        assert!(cache.get(Source::Deezer, &query).is_none());
        cache
            .0
            .lock()
            .unwrap()
            .execute("UPDATE responses SET stored_at = unixepoch() - 604800", [])
            .unwrap();
        assert!(cache.get(Source::Itunes, &query).is_none());
    }
    #[test]
    fn itunes_paces_shared_starts_and_honors_the_later_cooldown() {
        let mut schedule = RequestSchedule {
            starts: VecDeque::new(),
            next_start: None,
        };
        let start = Instant::now();
        let gap = Duration::from_millis(3_500);
        let minute = Duration::from_secs(60);
        assert_eq!(schedule.reserve(start, 20, minute, gap), None);
        assert_eq!(
            schedule.reserve(start + Duration::from_secs(1), 20, minute, gap),
            Some(Duration::from_millis(2_500))
        );
        assert_eq!(schedule.starts.len(), 1);

        schedule.defer(start, Duration::from_secs(20));
        schedule.defer(start, Duration::from_secs(5));
        assert_eq!(
            schedule.reserve(start + Duration::from_secs(19), 20, minute, gap),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            schedule.reserve(start + Duration::from_secs(20), 20, minute, gap),
            None
        );
        assert_eq!(schedule.starts.len(), 2);
    }

    #[test]
    fn retry_delay_accepts_seconds_and_http_dates() {
        use reqwest::{
            StatusCode,
            header::{HeaderMap, HeaderValue, RETRY_AFTER},
        };

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut headers = HeaderMap::new();
        assert_eq!(
            retry_delay(StatusCode::TOO_MANY_REQUESTS, &headers, now),
            Some(Duration::from_secs(60))
        );
        assert_eq!(retry_delay(StatusCode::FORBIDDEN, &headers, now), None);

        headers.insert(RETRY_AFTER, HeaderValue::from_static("15"));
        assert_eq!(
            retry_delay(StatusCode::TOO_MANY_REQUESTS, &headers, now),
            Some(Duration::from_secs(15))
        );
        let retry_at = httpdate::fmt_http_date(now + Duration::from_secs(30));
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&retry_at).unwrap());
        assert_eq!(
            retry_delay(StatusCode::SERVICE_UNAVAILABLE, &headers, now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(retry_delay(StatusCode::OK, &headers, now), None);
    }
    #[test]
    fn stopping_online_lookup_keeps_proposals_already_collected() {
        let files = ["First", "Second", "Third"].map(|title| FileSnapshot {
            id: title.into(),
            path: format!("{title}.mp3"),
            tags: Tags::from([
                ("title".into(), vec![title.into()]),
                ("artist".into(), vec!["Artist".into()]),
            ]),
        });
        let stop = std::sync::atomic::AtomicBool::new(false);
        let output = run_catalogs(
            &files,
            &[Source::Itunes],
            false,
            || stop.load(Ordering::Acquire),
            || true,
            |event| {
                if matches!(event, LookupProgress::TracksChecked { completed: 1, .. }) {
                    stop.store(true, Ordering::Release);
                }
            },
            |source, query, cancelled| {
                let Query::Text { title, .. } = query else {
                    anyhow::bail!("Unexpected search");
                };
                if title != "First" {
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !cancelled() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(5));
                    }
                    anyhow::bail!("Lookup interrupted");
                }
                CatalogResults::parse(
                    source,
                    serde_json::json!({"results":[{
                        "trackName":"First","artistName":"Artist","collectionName":"Album"
                    }]}),
                )
            },
        )
        .unwrap();
        assert_eq!(output.proposals.len(), 1);
        assert!(
            matches!(&output.proposals[0].target, ProposalTarget::File { id } if id == "First")
        );
    }
    #[test]
    fn a_404_at_startup_or_during_lookup_does_not_disable_the_catalog() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        fn not_found() -> reqwest::Error {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                socket
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            });
            let error = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap()
                .get(url)
                .send()
                .unwrap()
                .error_for_status()
                .unwrap_err();
            server.join().unwrap();
            error
        }

        let files = [
            "Missing at startup",
            "Missing later",
            "Timeout",
            "Match",
            "No tags",
        ]
        .map(|title| FileSnapshot {
            id: title.to_owned(),
            path: format!("{title}.mp3"),
            tags: if title == "No tags" {
                Tags::new()
            } else {
                Tags::from([
                    ("title".into(), vec![title.to_owned()]),
                    ("artist".into(), vec!["Artist".into()]),
                ])
            },
        });

        let output = run_catalogs(
            &files,
            &[Source::Itunes],
            false,
            || false,
            || false,
            |_| {},
            |source, query, _| {
                let Query::Text { title, .. } = query else {
                    anyhow::bail!("Unexpected query");
                };
                match title.as_str() {
                    "Missing at startup" | "Missing later" => Err(not_found().into()),
                    "Timeout" => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "fixture timeout",
                    )
                    .into()),
                    "Match" => CatalogResults::parse(
                        source,
                        serde_json::json!({"results":[{
                            "trackName":"Match", "artistName":"Artist", "collectionName":"Album"
                        }]}),
                    ),
                    _ => anyhow::bail!("Unexpected track {title}"),
                }
            },
        )
        .unwrap();
        assert_eq!(output.proposals.len(), 1);
        assert!(
            matches!(&output.proposals[0].target, ProposalTarget::File { id } if id == "Match")
        );
        let messages: Vec<_> = output
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(messages.contains(
            &"Skipped 1 track: insufficient identifying tags for the selected catalogs."
        ));
        assert!(
            messages.contains(
                &"Skipped 2 tracks: no unambiguous match in the catalogs that responded."
            )
        );
        assert!(
            messages.contains(&"Skipped 1 track: no usable response from any eligible catalog.")
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("iTunes unavailable"))
        );
    }
    #[test]
    fn force_refresh_bypasses_and_replaces_existing_results() {
        let dir = tempfile::tempdir().unwrap();
        let cache = CatalogCache::open(&dir.path().join("catalog.sqlite3")).unwrap();
        let source = Source::Itunes;
        let query = Query::Text {
            title: "Track".into(),
            artist: "Artist".into(),
        };
        let old = serde_json::json!({"results":[{"trackName":"Track","primaryGenreName":"Old"}]});
        let fresh = serde_json::json!({"results":[{"trackName":"Track","primaryGenreName":"New"}]});
        assert!(cache.put(source, &query, &old));

        cache
            .lookup(source, &query, false, || panic!("Expected a cache hit"))
            .unwrap();
        cache
            .lookup(source, &query, true, || Ok(fresh.clone()))
            .unwrap();
        assert_eq!(cache.get(source, &query), Some(fresh.clone()));
        assert!(
            cache
                .lookup(source, &query, true, || anyhow::bail!("timeout"))
                .is_err()
        );
        assert_eq!(cache.get(source, &query), Some(fresh));

        cache
            .lookup(source, &query, true, || {
                Ok(serde_json::json!({"results":[]}))
            })
            .unwrap();
        assert!(cache.get(source, &query).is_none());
    }
}
