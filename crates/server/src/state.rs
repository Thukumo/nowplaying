use nowplaying_api::{Listen, NowPlaying};
use nowplaying_proto::Listen as SubmittedListen;

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;

const KEEP_LISTENS: usize = 100;

pub fn unix_now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap_or(i64::MAX)
}

pub struct State {
    listens: VecDeque<Listen>,
    // TODO: track now-playing per client/origin instead of globally. With this
    // single slot, simultaneous clients overwrite each other's state and one
    // client's stop can only be disambiguated by origin+title.
    now_playing: Option<NowPlaying>,
    log: Option<File>,
}

impl State {
    /// In-memory only state; the history is capped at `KEEP_LISTENS` rows.
    pub const fn new() -> Self {
        Self {
            listens: VecDeque::new(),
            now_playing: None,
            log: None,
        }
    }

    /// State backed by a JSONL history file: every stored listen is appended
    /// to the file, while the in-memory history served by the API is capped
    /// at `KEEP_LISTENS` rows. Malformed lines are skipped on load.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let mut listens = match File::open(path) {
            Ok(file) => BufReader::new(file)
                .lines()
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("cannot read {}", path.display()))?
                .iter()
                .filter_map(|line| {
                    serde_json::from_str(line)
                        .inspect_err(|e| {
                            eprintln!("nowplaying: skipping malformed history line: {e}");
                        })
                        .ok()
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => VecDeque::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot open {}", path.display())),
        };
        if listens.len() > KEEP_LISTENS {
            listens.drain(..listens.len() - KEEP_LISTENS);
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot open {} for appending", path.display()))?;
        Ok(Self {
            listens,
            now_playing: None,
            log: Some(log),
        })
    }

    /// Store the latest report as the current now playing state.
    /// The server keeps no history or extrapolation anchors of its own;
    /// freshness and position accuracy are the reporting client's job.
    pub fn report_now_playing(&mut self, listen: &SubmittedListen, now: i64) {
        let origin = listen.origin();
        let artist = listen.track_metadata.artist_name.clone();
        let title = listen.track_metadata.track_name.clone();
        let paused = listen
            .track_metadata
            .additional_info
            .paused
            .unwrap_or(false);

        // The playback session is identified by reporter (origin) and title.
        // Artist and album can be corrected while the same track is playing,
        // so they are metadata, not identity.
        let same_track = self
            .now_playing
            .as_ref()
            .is_some_and(|np| np.origin == origin && np.title == title);

        if listen
            .track_metadata
            .additional_info
            .stopped
            .unwrap_or(false)
        {
            // Only clear the report that is actually current. Another client's
            // stop must not erase a different active client. This is still
            // global state; a per-origin/client map is the long-term fix.
            if same_track {
                self.now_playing = None;
            }
            return;
        }

        self.now_playing = Some(NowPlaying {
            origin,
            origin_url: listen.track_metadata.additional_info.origin_url.clone(),
            artist,
            title,
            album: listen.track_metadata.release_name.clone(),
            length: listen.track_metadata.additional_info.duration_seconds(),
            paused,
            position: listen.track_metadata.additional_info.position,
            started_at: if same_track {
                self.now_playing.as_ref().unwrap().started_at
            } else {
                now
            },
            updated_at: now,
        });
    }

    pub fn insert_listen(
        &mut self,
        listen: &SubmittedListen,
        now: i64,
        played_seconds: Option<i64>,
    ) {
        let row = Listen {
            listened_at: listen.listened_at.unwrap_or(now),
            artist: listen.track_metadata.artist_name.clone(),
            title: listen.track_metadata.track_name.clone(),
            album: listen.track_metadata.release_name.clone(),
            duration: listen.track_metadata.additional_info.duration_seconds(),
            played_seconds,
            origin: listen.origin(),
            origin_url: listen.track_metadata.additional_info.origin_url.clone(),
        };
        if let Some(log) = &mut self.log {
            match serde_json::to_string(&row) {
                Ok(mut line) => {
                    line.push('\n');
                    if let Err(e) = log.write_all(line.as_bytes()) {
                        eprintln!("nowplaying: failed to append history: {e}");
                    }
                }
                Err(e) => eprintln!("nowplaying: failed to serialize history row: {e}"),
            }
        }
        self.listens.push_back(row);
        if self.listens.len() > KEEP_LISTENS {
            self.listens.pop_front();
        }
    }

    pub const fn latest_now_playing(&self) -> Option<&NowPlaying> {
        self.now_playing.as_ref()
    }

    pub fn list_listens(&self, limit: usize) -> Vec<Listen> {
        self.listens.iter().rev().take(limit).cloned().collect()
    }

    /// Whether a listen with the same effective identity is already in the
    /// recent history. `single` submissions use this to make client retries
    /// idempotent: `listened_at` is the client's playback start time, so a
    /// retry carries the same value while a genuine re-listen does not.
    pub fn contains_listen(
        &self,
        listened_at: i64,
        origin: &str,
        artist: &str,
        title: &str,
    ) -> bool {
        self.listens.iter().rev().any(|row| {
            row.listened_at == listened_at
                && row.origin == origin
                && row.artist == artist
                && row.title == title
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nowplaying_proto::{AdditionalInfo, TrackMetadata};

    fn listen(
        origin: &str,
        artist: &str,
        title: &str,
        paused: bool,
        stopped: bool,
        position: Option<f64>,
    ) -> SubmittedListen {
        SubmittedListen {
            listened_at: None,
            track_metadata: TrackMetadata {
                artist_name: artist.to_string(),
                track_name: title.to_string(),
                release_name: None,
                additional_info: AdditionalInfo {
                    duration: Some(200),
                    duration_ms: None,
                    music_service_name: Some(origin.to_string()),
                    media_player: None,
                    origin_url: None,
                    position,
                    paused: paused.then_some(true),
                    stopped: stopped.then_some(true),
                },
            },
        }
    }

    #[test]
    fn stop_only_clears_the_matching_report() {
        let mut state = State::new();
        state.report_now_playing(
            &listen("player-a", "artist-a", "track-a", false, false, None),
            100,
        );

        state.report_now_playing(
            &listen("player-b", "artist-b", "track-b", false, true, None),
            101,
        );
        assert!(state.latest_now_playing().is_some());

        state.report_now_playing(
            &listen("player-a", "artist-a", "track-a", false, true, None),
            102,
        );
        assert!(state.latest_now_playing().is_none());
    }

    #[test]
    fn artist_correction_keeps_the_session() {
        let mut state = State::new();
        state.report_now_playing(
            &listen("player-a", "artist", "track-a", false, false, Some(10.0)),
            100,
        );
        state.report_now_playing(
            &listen(
                "player-a",
                "artist feat. someone",
                "track-a",
                false,
                false,
                Some(20.0),
            ),
            110,
        );

        let np = state.latest_now_playing().expect("now playing");
        assert_eq!(np.artist, "artist feat. someone");
        assert_eq!(np.started_at, 100);
        assert_eq!(np.position, Some(20.0));
    }

    #[test]
    fn title_change_starts_a_new_session() {
        let mut state = State::new();
        state.report_now_playing(
            &listen("player-a", "artist", "track-a", false, false, None),
            100,
        );
        state.report_now_playing(
            &listen("player-a", "artist", "track-b", false, false, None),
            150,
        );

        let np = state.latest_now_playing().expect("now playing");
        assert_eq!(np.title, "track-b");
        assert_eq!(np.started_at, 150);
    }

    #[test]
    fn detects_duplicate_listens_for_retry() {
        let mut state = State::new();
        state.insert_listen(
            &listen("player-a", "artist-a", "track-a", false, false, None),
            100,
            Some(30),
        );

        assert!(state.contains_listen(100, "player-a", "artist-a", "track-a"));
        assert!(!state.contains_listen(101, "player-a", "artist-a", "track-a"));
        assert!(!state.contains_listen(100, "player-b", "artist-a", "track-a"));
        assert!(!state.contains_listen(100, "player-a", "artist-a", "track-b"));
    }

    #[test]
    fn pause_updates_status_and_position() {
        let mut state = State::new();
        state.report_now_playing(
            &listen("player-a", "artist", "track-a", false, false, Some(50.0)),
            100,
        );
        state.report_now_playing(
            &listen("player-a", "artist", "track-a", true, false, Some(74.0)),
            120,
        );

        let np = state.latest_now_playing().expect("now playing");
        assert!(np.paused);
        assert_eq!(np.started_at, 100);
        assert_eq!(np.position, Some(74.0));
    }
}
