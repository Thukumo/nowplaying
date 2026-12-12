use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// Maximum number of durable requests (scrobbles and stops) kept for retry.
const QUEUE_CAP: usize = 32;
/// Maximum number of queued requests sent per poll-loop iteration.
const FLUSH_BUDGET: usize = 8;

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

struct Client {
    http: reqwest::blocking::Client,
    config: Config,
    /// Scrobbles and stops that failed transiently, oldest first. Only
    /// `single` and `playing_now`+`stopped` requests are queued; plain
    /// `playing_now` snapshots are superseded by the next poll.
    ///
    /// The queue lives in memory only: a crash of this process still loses
    /// whatever is pending.
    pending: VecDeque<SubmitRequest>,
}

impl Client {
    const fn new(http: reqwest::blocking::Client, config: Config) -> Self {
        Self {
            http,
            config,
            pending: VecDeque::new(),
        }
    }

    /// Attempt a request exactly once, without touching the retry queue.
    fn send_once(&self, req: &SubmitRequest) -> SendOutcome {
        let url = format!("{}/1/submit-listens", self.config.server);
        match self
            .http
            .post(&url)
            .header("Authorization", format!("Token {}", self.config.token))
            .json(req)
            .send()
        {
            Ok(resp) if resp.status().is_success() => SendOutcome::Success,
            Ok(resp) => {
                let outcome = classify_status(resp.status().as_u16());
                eprintln!(
                    "nowplaying: {} returned {} for {}",
                    self.config.server,
                    resp.status(),
                    req.listen_type
                );
                outcome
            }
            Err(e) => {
                eprintln!(
                    "nowplaying: failed to POST {} to {}: {e}",
                    req.listen_type, self.config.server
                );
                SendOutcome::Transient
            }
        }
    }

    /// Send a request that matters (a scrobble or a stop): transient failures
    /// are queued for retry, permanent ones are logged and dropped.
    fn post(&mut self, req: SubmitRequest) {
        // While older requests are pending, enqueue behind them rather than
        // sending out of order: a stop must not overtake the scrobble that
        // was produced just before it.
        if !self.pending.is_empty() {
            self.enqueue(req);
            return;
        }
        match self.send_once(&req) {
            SendOutcome::Success => {}
            SendOutcome::Permanent => eprintln!(
                "nowplaying: dropping {} after a non-retryable response",
                req.listen_type
            ),
            SendOutcome::Transient => self.enqueue(req),
        }
    }

    /// Send a state snapshot. `playing_now` reports are superseded by the next
    /// poll, so a failure is only logged, never retried.
    fn post_snapshot(&self, req: &SubmitRequest) {
        if self.send_once(req) == SendOutcome::Transient {
            eprintln!(
                "nowplaying: {} not retried; the next poll refreshes playback state",
                req.listen_type
            );
        }
    }

    fn enqueue(&mut self, req: SubmitRequest) {
        if self.pending.len() >= QUEUE_CAP {
            if let Some(dropped) = self.pending.pop_front() {
                eprintln!(
                    "nowplaying: retry queue full ({QUEUE_CAP}), dropped oldest {} request",
                    dropped.listen_type
                );
            }
        }
        eprintln!(
            "nowplaying: queued {} for retry ({}/{QUEUE_CAP} pending)",
            req.listen_type,
            self.pending.len() + 1
        );
        self.pending.push_back(req);
    }

    /// Retry pending requests in order. Stops at the first transient failure
    /// so an unreachable server does not stall the poll loop.
    fn flush_pending(&mut self) {
        let mut sent = 0;
        while sent < FLUSH_BUDGET {
            let outcome = {
                let Some(req) = self.pending.front() else {
                    break;
                };
                self.send_once(req)
            };
            match outcome {
                // Delivered or undeliverable for good: either way it must not
                // be retried.
                SendOutcome::Success | SendOutcome::Permanent => {
                    self.pending.pop_front();
                    sent += 1;
                }
                SendOutcome::Transient => break,
            }
        }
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
            self.post_snapshot(&req);
        }
    }

    fn post_scrobble(&mut self, info: &PlayerInfo, listened_at: i64) {
        let req = SubmitRequest {
            listen_type: "single".to_string(),
            payload: vec![Listen {
                listened_at: Some(listened_at),
                track_metadata: info.to_track_metadata(None),
            }],
        };
        self.post(req);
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
            client.post_scrobble(track, self.started_at);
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
        // appearance/disappearance) with the periodic poll as a safety net.
        let wake = watcher.as_ref().map(|watcher| watcher.wait(poll_interval));
        match wake {
            None => std::thread::sleep(poll_interval),
            Some(Wake::Closed) => {
                eprintln!("nowplaying: MPRIS signal watcher exited; falling back to polling");
                watcher = None;
                std::thread::sleep(poll_interval);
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
    }
}

#[cfg(test)]
mod tests {
    use super::{
        classify_status, retryable, Client, Config, Listen, SendOutcome, SubmitRequest,
        TrackMetadata, QUEUE_CAP,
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

    fn request(listen_type: &str, listened_at: i64) -> SubmitRequest {
        SubmitRequest {
            listen_type: listen_type.to_string(),
            payload: vec![Listen {
                listened_at: Some(listened_at),
                track_metadata: TrackMetadata {
                    artist_name: String::new(),
                    track_name: String::new(),
                    release_name: None,
                    additional_info: AdditionalInfo::default(),
                },
            }],
        }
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
        let mut client = test_client();
        for i in 0..i64::try_from(QUEUE_CAP + 2).unwrap() {
            client.enqueue(request("single", i));
        }
        assert_eq!(client.pending.len(), QUEUE_CAP);
        // The two oldest entries were dropped, and the rest stayed in order.
        let first = client.pending.front().unwrap().payload[0].listened_at;
        let last = client.pending.back().unwrap().payload[0].listened_at;
        assert_eq!(first, Some(2));
        assert_eq!(last, Some(i64::try_from(QUEUE_CAP + 1).unwrap()));
    }
}
