use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use mpris::{PlaybackStatus, Player, PlayerFinder};
use nowplaying_proto::{AdditionalInfo, Listen, SubmitRequest, TrackMetadata};

mod mpris_events;

use mpris_events::{SignalWatcher, Wake};

struct Config {
    server: String,
    token: String,
    poll_seconds: u64,
    min_play_seconds: i64,
    mpris_events: bool,
}

impl Config {
    fn from_env() -> Result<Self> {
        let server = std::env::var("NOWPLAYING_SERVER").context("NOWPLAYING_SERVER must be set")?;
        let token = std::env::var("NOWPLAYING_TOKEN").context("NOWPLAYING_TOKEN must be set")?;
        Ok(Self {
            server,
            token,
            poll_seconds: env_parse("NOWPLAYING_POLL_SECONDS").unwrap_or(5),
            min_play_seconds: env_parse("NOWPLAYING_MIN_PLAY_SECONDS").unwrap_or(15),
            mpris_events: env_flag("NOWPLAYING_MPRIS_EVENTS"),
        })
    }
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|s| s.parse().ok())
}

/// Default-on boolean env flag; `0` and `false` disable it.
fn env_flag(name: &str) -> bool {
    std::env::var(name).map_or(true, |value| {
        value != "0" && !value.eq_ignore_ascii_case("false")
    })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[derive(Debug, Clone)]
struct PlayerInfo {
    player: String,
    status: PlaybackStatus,
    artist: String,
    title: String,
    album: Option<String>,
    length_secs: Option<i64>,
    url: Option<String>,
    position: Option<f64>,
}

impl PlayerInfo {
    fn to_track_metadata(&self, paused: Option<bool>) -> TrackMetadata {
        TrackMetadata {
            artist_name: self.artist.clone(),
            track_name: self.title.clone(),
            release_name: self.album.clone().filter(|s| !s.is_empty()),
            additional_info: AdditionalInfo {
                duration: self.length_secs.filter(|d| *d > 0),
                duration_ms: None,
                music_service_name: Some(self.player.clone()),
                media_player: Some(self.player.clone()),
                origin_url: self.url.clone(),
                position: self.position,
                paused,
                stopped: None,
                played_seconds: None,
            },
        }
    }
}

fn read_player(player: &Player) -> Result<PlayerInfo> {
    let player_name = player.bus_name_trimmed().to_string();
    let status = player
        .get_playback_status()
        .context("get_playback_status")?;
    let meta = player.get_metadata().unwrap_or_default();
    let artist = meta.artists().unwrap_or_default().join(", ");
    let title = meta.title().unwrap_or_default().to_string();
    let album = meta.album_name().map(str::to_string);
    let length_secs = meta
        .length()
        .map(|d| i64::try_from(d.as_micros() / 1_000_000).unwrap_or(i64::MAX));
    let url = meta.url().map(str::to_string);
    let position = player
        .get_position()
        .ok()
        .map(|duration| duration.as_secs_f64());
    Ok(PlayerInfo {
        player: player_name,
        status,
        artist,
        title,
        album,
        length_secs,
        url,
        position,
    })
}

/// Maximum number of queued requests kept in the outbox.
const QUEUE_CAP: usize = 32;
/// Maximum number of queued requests sent per poll-loop iteration.
const FLUSH_BUDGET: usize = 8;
/// First retry delay after a transient failure; doubles up to `RETRY_CAP`.
const RETRY_BASE: Duration = Duration::from_secs(5);
const RETRY_CAP: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendOutcome {
    /// The server accepted the request (2xx).
    Success,
    /// Retrying cannot help (4xx except 429); the request is dropped.
    Permanent,
    /// The server or the network is in a bad state (5xx, 429, transport
    /// errors); the request is kept for a later attempt.
    Transient,
}

/// Whether a non-success HTTP status is worth retrying later.
fn retryable(status: u16) -> bool {
    status == 429 || (500..=599).contains(&status)
}

fn classify_status(status: u16) -> SendOutcome {
    if (200..=299).contains(&status) {
        SendOutcome::Success
    } else if retryable(status) {
        SendOutcome::Transient
    } else {
        SendOutcome::Permanent
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// A fact that must reach the server: scrobbles and stops. Retried in
    /// order and never overtaken by newer requests.
    Durable,
    /// The current playback state: superseded by the next poll. Never retried
    /// and replaced by a newer snapshot for the same origin.
    Snapshot,
}

#[derive(Debug)]
struct QueuedRequest {
    request: SubmitRequest,
    delivery: Delivery,
}

fn request_origin(request: &SubmitRequest) -> Option<String> {
    request.payload.first().map(Listen::origin)
}

/// A single ordered outbox for everything the client sends.
///
/// Requests are enqueued at the tail when they are generated, so the queue
/// order is the generation order. A transient failure leaves a durable request
/// at the head (blocking later requests and preserving order); snapshots are
/// simply dropped because the next poll regenerates them.
///
/// The queue lives in memory only: a crash of this process still loses
/// whatever is pending.
#[derive(Debug, Default)]
struct Outbox {
    queue: VecDeque<QueuedRequest>,
    failures: u32,
    retry_at: Option<Instant>,
}

impl Outbox {
    fn new() -> Self {
        Self::default()
    }

    fn submit_durable(&mut self, request: SubmitRequest) {
        if self.queue.len() >= QUEUE_CAP {
            // Prefer dropping a stale snapshot over a durable scrobble/stop.
            if let Some(index) = self
                .queue
                .iter()
                .position(|queued| queued.delivery == Delivery::Snapshot)
            {
                if let Some(dropped) = self.queue.remove(index) {
                    eprintln!(
                        "nowplaying: outbox full ({QUEUE_CAP}), dropped queued {} snapshot",
                        dropped.request.listen_type
                    );
                }
            } else if let Some(dropped) = self.queue.pop_front() {
                eprintln!(
                    "nowplaying: outbox full ({QUEUE_CAP}), dropped oldest {} request",
                    dropped.request.listen_type
                );
            }
        }
        self.queue.push_back(QueuedRequest {
            request,
            delivery: Delivery::Durable,
        });
    }

    fn submit_snapshot(&mut self, request: SubmitRequest) {
        // A newer snapshot for the same origin supersedes any queued one.
        // Keeping it at the tail also preserves its position relative to
        // durable events generated in between.
        if let Some(origin) = request_origin(&request) {
            self.queue.retain(|queued| {
                queued.delivery != Delivery::Snapshot
                    || request_origin(&queued.request).as_deref() != Some(origin.as_str())
            });
        }
        if self.queue.len() >= QUEUE_CAP {
            eprintln!(
                "nowplaying: outbox full ({QUEUE_CAP}), dropped newest {} snapshot",
                request.listen_type
            );
            return;
        }
        self.queue.push_back(QueuedRequest {
            request,
            delivery: Delivery::Snapshot,
        });
    }

    fn retry_delay(&self) -> Duration {
        let exponent = self.failures.saturating_sub(1).min(4);
        (RETRY_BASE * (1u32 << exponent)).min(RETRY_CAP)
    }

    /// Drain the queue in order until the budget, a transient failure on the
    /// head, or the retry deadline stops us.
    fn flush_at(&mut self, now: Instant, mut send: impl FnMut(&SubmitRequest) -> SendOutcome) {
        let mut attempts = 0;
        while attempts < FLUSH_BUDGET {
            if self.retry_at.is_some_and(|retry_at| now < retry_at) {
                break;
            }
            let (delivery, listen_type, outcome) = {
                let Some(front) = self.queue.front() else {
                    break;
                };
                let delivery = front.delivery;
                let listen_type = front.request.listen_type.clone();
                (delivery, listen_type, send(&front.request))
            };
            attempts += 1;
            match outcome {
                SendOutcome::Success => {
                    self.queue.pop_front();
                    self.failures = 0;
                    self.retry_at = None;
                }
                SendOutcome::Permanent => {
                    self.queue.pop_front();
                    self.failures = 0;
                    self.retry_at = None;
                    eprintln!("nowplaying: dropping {listen_type} after a non-retryable response");
                }
                SendOutcome::Transient => {
                    self.failures = self.failures.saturating_add(1);
                    self.retry_at = Some(now + self.retry_delay());
                    match delivery {
                        Delivery::Durable => {
                            // Leave it at the head so newer requests cannot
                            // overtake it.
                            eprintln!(
                                "nowplaying: will retry {listen_type} ({} pending)",
                                self.queue.len()
                            );
                        }
                        Delivery::Snapshot => {
                            // Snapshots are superseded by the next poll; never
                            // retry or let one block newer state forever.
                            self.queue.pop_front();
                            eprintln!(
                                "nowplaying: {listen_type} not retried; the next poll refreshes playback state"
                            );
                        }
                    }
                    break;
                }
            }
        }
    }

    /// How long the main loop may sleep before the outbox needs attention.
    fn next_wait(&self, poll_interval: Duration, now: Instant) -> Duration {
        if self.queue.is_empty() {
            return poll_interval;
        }
        match self.retry_at {
            Some(retry_at) if now < retry_at => {
                retry_at.saturating_duration_since(now).min(poll_interval)
            }
            // Nothing is waiting on backoff: either the retry is due now or
            // more than `FLUSH_BUDGET` requests remain from the last flush.
            _ => Duration::ZERO,
        }
    }
}

struct Client {
    http: reqwest::blocking::Client,
    config: Config,
    outbox: Outbox,
}

impl Client {
    fn new(http: reqwest::blocking::Client, config: Config) -> Self {
        Self {
            http,
            config,
            outbox: Outbox::new(),
        }
    }

    /// Queue a durable request (a scrobble or a stop). It stays at the head on
    /// a transient failure so newer requests cannot overtake it.
    fn post(&mut self, req: SubmitRequest) {
        self.outbox.submit_durable(req);
    }

    /// Queue a state snapshot. It is coalesced with older snapshots for the
    /// same origin and dropped on a transient failure because the next poll
    /// refreshes the current playback state.
    fn post_snapshot(&mut self, req: SubmitRequest) {
        self.outbox.submit_snapshot(req);
    }

    /// Send queued requests in order. Stops at the first transient failure
    /// so an unreachable server does not stall the poll loop.
    fn flush_pending(&mut self) {
        let Self {
            http,
            config,
            outbox,
        } = self;
        outbox.flush_at(Instant::now(), |req| send_once(http, config, req));
    }

    fn next_wait(&self, poll_interval: Duration) -> Duration {
        self.outbox.next_wait(poll_interval, Instant::now())
    }

    fn post_playing(&mut self, info: &PlayerInfo) {
        self.post_state(info, None, false);
    }

    fn post_paused(&mut self, info: &PlayerInfo) {
        self.post_state(info, Some(true), false);
    }

    fn post_stopped(&mut self, info: &PlayerInfo) {
        self.post_state(info, None, true);
    }

    fn post_state(&mut self, info: &PlayerInfo, paused: Option<bool>, stopped: bool) {
        let mut metadata = info.to_track_metadata(paused);
        metadata.additional_info.stopped = stopped.then_some(true);
        let req = SubmitRequest {
            listen_type: "playing_now".to_string(),
            payload: vec![Listen {
                listened_at: None,
                track_metadata: metadata,
            }],
        };
        if stopped {
            // A stop is a durable event: losing it would leave the dashboard
            // showing a track that is no longer playing.
            self.post(req);
        } else {
            self.post_snapshot(req);
        }
    }

    fn post_scrobble(&mut self, info: &PlayerInfo, listened_at: i64, played_seconds: i64) {
        let mut metadata = info.to_track_metadata(None);
        metadata.additional_info.played_seconds = Some(played_seconds);
        let req = SubmitRequest {
            listen_type: "single".to_string(),
            payload: vec![Listen {
                listened_at: Some(listened_at),
                track_metadata: metadata,
            }],
        };
        self.post(req);
    }
}

/// Attempt a request exactly once, without touching the outbox.
fn send_once(
    http: &reqwest::blocking::Client,
    config: &Config,
    req: &SubmitRequest,
) -> SendOutcome {
    let url = format!("{}/1/submit-listens", config.server);
    match http
        .post(&url)
        .header("Authorization", format!("Token {}", config.token))
        .json(req)
        .send()
    {
        Ok(resp) if resp.status().is_success() => SendOutcome::Success,
        Ok(resp) => {
            let outcome = classify_status(resp.status().as_u16());
            eprintln!(
                "nowplaying: {} returned {} for {}",
                config.server,
                resp.status(),
                req.listen_type
            );
            outcome
        }
        Err(e) => {
            eprintln!(
                "nowplaying: failed to POST {} to {}: {e}",
                req.listen_type, config.server
            );
            SendOutcome::Transient
        }
    }
}

#[derive(Default)]
struct BridgeState {
    track: Option<PlayerInfo>,
    started_at: i64,
    segment_start: i64,
    played: i64,
}

impl BridgeState {
    fn finalize(&self, client: &mut Client, track: &PlayerInfo, now: i64) {
        let active = if track.status == PlaybackStatus::Playing {
            now - self.segment_start
        } else {
            0
        };
        if self.played + active >= client.config.min_play_seconds {
            // Stamp the duration now, at generation time, so delivery delays
            // (retry queue, offline server) do not change the history row.
            let played_seconds = (now - self.started_at).max(0);
            client.post_scrobble(track, self.started_at, played_seconds);
        }
    }

    fn on_player(&mut self, client: &mut Client, info: &PlayerInfo, now: i64) {
        if info.status == PlaybackStatus::Stopped {
            if let Some(last) = self.track.take() {
                self.finalize(client, &last, now);
                client.post_stopped(&last);
            }
            return;
        }

        if info.title.is_empty() {
            return;
        }

        let same_track = self
            .track
            .as_ref()
            .is_some_and(|t| t.player == info.player && t.title == info.title);

        if !same_track {
            if let Some(last) = self.track.take() {
                self.finalize(client, &last, now);
                if info.status == PlaybackStatus::Paused {
                    client.post_stopped(&last);
                }
            }
            if info.status == PlaybackStatus::Paused {
                client.post_paused(info);
            } else {
                client.post_playing(info);
            }
            self.track = Some(info.clone());
            self.started_at = now;
            self.segment_start = now;
            self.played = 0;
            return;
        }

        let Some(track) = self.track.as_mut() else {
            return;
        };
        // some players set origin_url (and friends) a moment after the track
        // starts; refresh the metadata we store, and report the current
        // position every poll so the dashboard can follow seeks and pauses.
        // Artist/title are metadata: the player can correct them mid-track.
        track.artist.clone_from(&info.artist);
        track.title.clone_from(&info.title);
        track.url.clone_from(&info.url);
        track.album.clone_from(&info.album);
        track.length_secs = info.length_secs;
        track.position = info.position;
        match (info.status, track.status) {
            (PlaybackStatus::Paused, PlaybackStatus::Playing) => {
                self.played += now - self.segment_start;
                self.segment_start = now;
                track.status = PlaybackStatus::Paused;
            }
            (PlaybackStatus::Playing, PlaybackStatus::Paused) => {
                self.segment_start = now;
                track.status = PlaybackStatus::Playing;
            }
            _ => {}
        }
        if info.status == PlaybackStatus::Paused {
            client.post_paused(info);
        } else {
            client.post_playing(info);
        }
    }

    fn on_no_player(&mut self, client: &mut Client, now: i64) {
        if let Some(track) = self.track.take() {
            self.finalize(client, &track, now);
            client.post_stopped(&track);
        }
    }

    fn tracked_player(&self) -> Option<&str> {
        self.track.as_ref().map(|t| t.player.as_str())
    }
}

fn find_player_by_bus_name(finder: &PlayerFinder, name: &str) -> Option<Player> {
    let players = finder.iter_players().ok()?;
    players
        .into_iter()
        .filter_map(Result::ok)
        .find(|p| p.bus_name_trimmed() == name)
}

fn main() -> Result<()> {
    let config = Config::from_env()?;
    let http = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .build()
        .context("cannot build http client")?;
    let mut client = Client::new(http, config);
    let finder = PlayerFinder::new().context("cannot connect to the D-Bus session bus")?;

    let mut watcher = if client.config.mpris_events {
        match SignalWatcher::start() {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                eprintln!("nowplaying: MPRIS event watching disabled: {error:#}");
                None
            }
        }
    } else {
        None
    };
    let poll_interval = Duration::from_secs(client.config.poll_seconds);

    let mut state = BridgeState::default();

    loop {
        // Wake on MPRIS signals (seek, pause/resume, track change, player
        // appearance/disappearance), the periodic poll, or the outbox retry
        // deadline.
        let wait = client.next_wait(poll_interval);
        let wake = watcher.as_ref().map(|watcher| watcher.wait(wait));
        match wake {
            None => std::thread::sleep(wait),
            Some(Wake::Closed) => {
                eprintln!("nowplaying: MPRIS signal watcher exited; falling back to polling");
                watcher = None;
                std::thread::sleep(wait);
            }
            Some(Wake::Signal | Wake::Timeout) => {}
        }
        // Retry queued scrobbles/stops before reading MPRIS, so new events are
        // appended behind older ones and ordering is preserved.
        client.flush_pending();
        let now = unix_now();
        // While everything is paused, keep reporting the player we were
        // already tracking instead of flipping to an arbitrary paused one
        // (find_active prefers the alphabetically first paused player).
        let preferred = state
            .tracked_player()
            .and_then(|name| find_player_by_bus_name(&finder, name));

        let player = match finder.find_active() {
            Ok(player) => match player.get_playback_status() {
                Ok(PlaybackStatus::Paused) => preferred.or(Some(player)),
                _ => Some(player),
            },
            Err(mpris::FindingError::NoPlayerFound) => None,
            Err(e) => {
                eprintln!("nowplaying: failed to find player: {e:#}");
                continue;
            }
        };

        match player {
            Some(player) => match read_player(&player) {
                Ok(info) => state.on_player(&mut client, &info, now),
                Err(e) => eprintln!("nowplaying: failed to read player: {e:#}"),
            },
            None => state.on_no_player(&mut client, now),
        }
        // Deliver events generated in this iteration without waiting for the
        // next poll, while still respecting the outbox order.
        client.flush_pending();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use mpris::PlaybackStatus;

    use super::{
        classify_status, retryable, BridgeState, Client, Config, Delivery, Listen, Outbox,
        PlayerInfo, SendOutcome, SubmitRequest, TrackMetadata, QUEUE_CAP, RETRY_BASE,
    };
    use nowplaying_proto::AdditionalInfo;

    fn test_client() -> Client {
        // No network is used by the tests below; the URL is never contacted.
        Client::new(
            reqwest::blocking::Client::new(),
            Config {
                server: "http://127.0.0.1:1".to_string(),
                token: "test".to_string(),
                poll_seconds: 5,
                min_play_seconds: 15,
                mpris_events: false,
            },
        )
    }

    fn request_for(
        origin: &str,
        listen_type: &str,
        listened_at: i64,
        title: &str,
    ) -> SubmitRequest {
        SubmitRequest {
            listen_type: listen_type.to_string(),
            payload: vec![Listen {
                listened_at: Some(listened_at),
                track_metadata: TrackMetadata {
                    artist_name: String::new(),
                    track_name: title.to_string(),
                    release_name: None,
                    additional_info: AdditionalInfo {
                        music_service_name: Some(origin.to_string()),
                        ..AdditionalInfo::default()
                    },
                },
            }],
        }
    }

    fn request(listen_type: &str, listened_at: i64) -> SubmitRequest {
        request_for("origin", listen_type, listened_at, "")
    }

    #[test]
    fn retryable_marks_transient_statuses() {
        assert!(retryable(429), "rate limiting should be retried");
        for status in [500, 502, 503, 504, 599] {
            assert!(retryable(status), "{status} should be retryable");
        }
    }

    #[test]
    fn retryable_rejects_final_statuses() {
        for status in [200, 201, 204, 301, 400, 401, 403, 404, 422] {
            assert!(!retryable(status), "{status} should not be retryable");
        }
    }

    #[test]
    fn classify_status_maps_http_results() {
        assert_eq!(classify_status(200), SendOutcome::Success);
        assert_eq!(classify_status(204), SendOutcome::Success);
        assert_eq!(classify_status(400), SendOutcome::Permanent);
        assert_eq!(classify_status(401), SendOutcome::Permanent);
        assert_eq!(classify_status(404), SendOutcome::Permanent);
        assert_eq!(classify_status(429), SendOutcome::Transient);
        assert_eq!(classify_status(500), SendOutcome::Transient);
        assert_eq!(classify_status(503), SendOutcome::Transient);
    }

    #[test]
    fn queue_keeps_order_and_drops_oldest_when_full() {
        let mut outbox = Outbox::new();
        for i in 0..i64::try_from(QUEUE_CAP + 2).unwrap() {
            outbox.submit_durable(request("single", i));
        }
        assert_eq!(outbox.queue.len(), QUEUE_CAP);
        // The two oldest entries were dropped, and the rest stayed in order.
        let first = outbox.queue.front().unwrap().request.payload[0].listened_at;
        let last = outbox.queue.back().unwrap().request.payload[0].listened_at;
        assert_eq!(first, Some(2));
        assert_eq!(last, Some(i64::try_from(QUEUE_CAP + 1).unwrap()));
    }

    #[test]
    fn durable_failure_stays_at_head_and_blocks_snapshots() {
        let mut outbox = Outbox::new();
        outbox.submit_durable(request_for("p1", "single", 10, "A"));
        outbox.submit_snapshot(request_for("p1", "playing_now", 0, "B"));

        let now = Instant::now();
        let mut outcomes = VecDeque::from([SendOutcome::Transient]);
        let mut sent = Vec::new();
        outbox.flush_at(now, |req| {
            sent.push(req.listen_type.clone());
            outcomes.pop_front().unwrap_or(SendOutcome::Success)
        });
        assert_eq!(sent, ["single"]);
        assert_eq!(outbox.queue.len(), 2);
        assert_eq!(outbox.queue.front().unwrap().delivery, Delivery::Durable);

        // Nothing is sent again before the backoff deadline.
        outbox.flush_at(now + Duration::from_millis(1), |_| {
            panic!("must not send before the retry deadline");
        });

        sent.clear();
        outbox.flush_at(now + RETRY_BASE, |req| {
            sent.push(req.listen_type.clone());
            SendOutcome::Success
        });
        assert_eq!(sent, ["single", "playing_now"]);
        assert!(outbox.queue.is_empty());
    }

    #[test]
    fn snapshot_failure_is_dropped_without_retry() {
        let mut outbox = Outbox::new();
        outbox.submit_snapshot(request_for("p1", "playing_now", 0, "A"));

        let now = Instant::now();
        let mut calls = 0;
        outbox.flush_at(now, |_| {
            calls += 1;
            SendOutcome::Transient
        });
        assert_eq!(calls, 1);
        assert!(outbox.queue.is_empty());

        outbox.flush_at(now + RETRY_BASE, |_| -> SendOutcome {
            panic!("a snapshot must never be retried");
        });
    }

    #[test]
    fn newer_snapshot_replaces_older_one_for_same_origin() {
        let mut outbox = Outbox::new();
        outbox.submit_snapshot(request_for("p1", "playing_now", 1, "A1"));
        outbox.submit_durable(request_for("p1", "single", 10, "D"));
        outbox.submit_snapshot(request_for("p2", "playing_now", 2, "B1"));
        outbox.submit_snapshot(request_for("p1", "playing_now", 3, "A2"));

        let queued: Vec<_> = outbox
            .queue
            .iter()
            .map(|queued| {
                (
                    queued.delivery,
                    queued.request.payload[0].track_metadata.track_name.as_str(),
                )
            })
            .collect();
        // A1 is superseded; D stays before the newer A2 because A2 was
        // generated later. B1 belongs to another origin and is untouched.
        assert_eq!(
            queued,
            [
                (Delivery::Durable, "D"),
                (Delivery::Snapshot, "B1"),
                (Delivery::Snapshot, "A2"),
            ]
        );
    }

    #[test]
    fn full_outbox_drops_new_snapshot_instead_of_durable() {
        let mut outbox = Outbox::new();
        for i in 0..i64::try_from(QUEUE_CAP).unwrap() {
            outbox.submit_durable(request("single", i));
        }
        outbox.submit_snapshot(request("playing_now", 999));
        assert_eq!(outbox.queue.len(), QUEUE_CAP);
        assert!(outbox
            .queue
            .iter()
            .all(|queued| queued.delivery == Delivery::Durable));
    }

    #[test]
    fn retry_backoff_grows_and_caps() {
        let mut outbox = Outbox::new();
        for (failures, seconds) in [(0, 5), (1, 5), (2, 10), (3, 20), (4, 40), (5, 60), (99, 60)] {
            outbox.failures = failures;
            assert_eq!(outbox.retry_delay(), Duration::from_secs(seconds));
        }
    }

    #[test]
    fn finalize_stamps_played_seconds_when_scrobble_is_generated() {
        let mut client = test_client();
        let state = BridgeState {
            started_at: 100,
            segment_start: 110,
            played: 10,
            ..BridgeState::default()
        };
        let info = PlayerInfo {
            player: "p1".to_string(),
            status: PlaybackStatus::Playing,
            artist: "artist".to_string(),
            title: "title".to_string(),
            album: None,
            length_secs: Some(200),
            url: None,
            position: Some(30.0),
        };
        state.finalize(&mut client, &info, 130);

        let queued = client.outbox.queue.front().expect("scrobble queued");
        assert_eq!(queued.request.listen_type, "single");
        assert_eq!(
            queued.request.payload[0]
                .track_metadata
                .additional_info
                .played_seconds,
            Some(30)
        );
    }
}
