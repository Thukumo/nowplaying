//! Read-side JSON contract for the nowplaying HTTP API.
//!
//! The server stores these types directly (in-memory state and the JSONL
//! history) and serializes them, while the dashboard deserializes them, so
//! adding, removing, or renaming a field is a compile error on both sides.
//! Write-side payloads (`ListenBrainz` submissions) live in `nowplaying-proto`;
//! they are a different contract and intentionally separate.
//!
//! The wire names are part of the public API. They are covered by the tests at
//! the bottom of this file, because the dashboard also runs against an older
//! deployed server during rolling upgrades.

use serde::{Deserialize, Serialize};

/// The current playing track, returned by `GET /api/v1/nowplaying`.
///
/// A `204 No Content` means nothing is playing (or the report has expired), so
/// this type is only used for a `200 OK` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NowPlaying {
    pub origin: String,
    pub origin_url: Option<String>,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    /// Track duration in seconds, exposed as `length` on the wire.
    pub length: Option<i64>,
    pub paused: bool,
    /// Playback position in seconds at `updated_at`, exactly as reported by the
    /// client (`None` for positionless clients; older servers omit it).
    /// Consumers that need the current position add `now - updated_at` while
    /// the track is not paused. The dashboard keeps the raw value on the wire
    /// and does that interpolation itself, so what the client reported stays
    /// observable.
    #[serde(default)]
    pub position: Option<f64>,
    /// When this track first became the now playing report; preserved across
    /// same-track reports so the playing period can be measured at the end.
    pub started_at: i64,
    /// When the latest report was received.
    pub updated_at: i64,
}

/// One row of listening history, returned by `GET /api/v1/listens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listen {
    pub listened_at: i64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub duration: Option<i64>,
    /// How long the track occupied the now playing slot. Newer clients stamp
    /// this when generating the scrobble so delayed delivery does not change
    /// it; older clients fall back to server-side measurement from the first
    /// report to the scrobble. None for imported/foreign rows.
    pub played_seconds: Option<i64>,
    pub origin: String,
    pub origin_url: Option<String>,
}

/// Response body of `GET /api/v1/listens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listens {
    pub count: usize,
    pub listens: Vec<Listen>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_playing() -> NowPlaying {
        NowPlaying {
            origin: "origin".to_string(),
            origin_url: None,
            artist: "artist".to_string(),
            title: "title".to_string(),
            album: None,
            length: Some(200),
            paused: false,
            position: Some(42.0),
            started_at: 100,
            updated_at: 110,
        }
    }

    fn listen() -> Listen {
        Listen {
            listened_at: 100,
            artist: "artist".to_string(),
            title: "title".to_string(),
            album: None,
            duration: Some(200),
            played_seconds: Some(120),
            origin: "origin".to_string(),
            origin_url: None,
        }
    }

    fn keys(value: &serde_json::Value) -> Vec<String> {
        let mut keys = value
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys
    }

    // These assertions are the contract test: the wire names are used by the
    // dashboard and by any other consumer of the read API.
    #[test]
    fn nowplaying_wire_names_are_stable() {
        let value = serde_json::to_value(now_playing()).unwrap();
        assert_eq!(
            keys(&value),
            [
                "album",
                "artist",
                "length",
                "origin",
                "origin_url",
                "paused",
                "position",
                "started_at",
                "title",
                "updated_at",
            ]
        );
    }

    #[test]
    fn listen_wire_names_are_stable() {
        let value = serde_json::to_value(listen()).unwrap();
        assert_eq!(
            keys(&value),
            [
                "album",
                "artist",
                "duration",
                "listened_at",
                "origin",
                "origin_url",
                "played_seconds",
                "title",
            ]
        );
    }

    #[test]
    fn listens_round_trip() {
        let body = Listens {
            count: 1,
            listens: vec![listen()],
        };
        let json = serde_json::to_string(&body).unwrap();
        assert_eq!(serde_json::from_str::<Listens>(&json).unwrap(), body);
    }

    #[test]
    fn nowplaying_without_position_is_readable() {
        // Rolling upgrades: a server that predates position reporting.
        let mut value = serde_json::to_value(now_playing()).unwrap();
        value.as_object_mut().unwrap().remove("position");
        let parsed: NowPlaying = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.position, None);
    }
}
