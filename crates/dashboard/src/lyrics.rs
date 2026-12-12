#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::time::Duration;

use serde::Deserialize;

use crate::LyricView;

struct LrcLine {
    at: f64,
    text: String,
}

pub struct Lyrics {
    synced: Vec<LrcLine>,
    plain: Vec<String>,
    instrumental: bool,
}

impl Lyrics {
    fn line_at(&self, position: f64) -> Option<usize> {
        let count = self.synced.partition_point(|line| line.at <= position);
        count.checked_sub(1)
    }

    pub fn view_at(&self, position: f64, duration: Option<i64>) -> LyricView {
        if self.instrumental {
            return LyricView {
                instrumental: true,
                ..LyricView::default()
            };
        }

        if !self.synced.is_empty() {
            let index = self.line_at(position).unwrap_or(0);
            let line = &self.synced[index];
            let next_at = self.synced.get(index + 1).map_or_else(
                || duration.map_or(line.at + 6.0, |duration| duration as f64),
                |next| next.at,
            );
            let span = (next_at - line.at).max(0.4);
            let progress = if position < line.at {
                0.0
            } else {
                ((position - line.at) / span).clamp(0.0, 1.0)
            };

            return LyricView {
                previous: index.checked_sub(1).map(|i| self.synced[i].text.clone()),
                current: Some(line.text.clone()),
                next: self.synced.get(index + 1).map(|next| next.text.clone()),
                instrumental: false,
                progress,
            };
        }

        if !self.plain.is_empty() {
            let total = duration
                .filter(|duration| *duration > 0)
                .map_or(0.0, |d| d as f64);
            let scaled = if total > 0.0 {
                (position / total * self.plain.len() as f64)
                    .clamp(0.0, self.plain.len() as f64 - 0.001)
            } else {
                0.0
            };
            let index = (scaled.floor() as usize).min(self.plain.len() - 1);

            return LyricView {
                previous: index.checked_sub(1).map(|i| self.plain[i].clone()),
                current: Some(self.plain[index].clone()),
                next: self.plain.get(index + 1).cloned(),
                instrumental: false,
                progress: scaled.fract().clamp(0.0, 1.0),
            };
        }

        LyricView::default()
    }
}

fn parse_plain(text: &str) -> Vec<String> {
    text.lines()
        .map(sanitize)
        .filter(|line| !line.is_empty())
        .collect()
}

fn parse_lrc(text: &str) -> Vec<LrcLine> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = Vec::new();

    for raw in text.lines() {
        let mut rest = raw.trim_start();
        let mut stamps = Vec::new();
        while let Some(inner) = rest.strip_prefix('[') {
            let Some(end) = inner.find(']') else {
                break;
            };
            let tag = &inner[..end];
            rest = &inner[end + 1..];
            if let Some(at) = parse_timestamp(tag) {
                stamps.push(at.as_secs_f64());
            }
        }
        let words = sanitize(&strip_word_timing(rest.trim()));
        if words.is_empty() {
            continue;
        }
        for at in stamps {
            lines.push(LrcLine {
                at,
                text: words.clone(),
            });
        }
    }

    lines.sort_by(|left, right| left.at.total_cmp(&right.at));
    lines.dedup_by(|left, right| {
        (left.at - right.at).abs() < f64::EPSILON && left.text == right.text
    });
    lines
}

fn strip_word_timing(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_string()
}

fn parse_timestamp(raw: &str) -> Option<Duration> {
    let raw = raw.trim();
    if raw.is_empty()
        || !raw
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == ':' || ch == '.')
    {
        return None;
    }

    let (whole, fraction) = raw
        .split_once('.')
        .map_or((raw, None), |(whole, fraction)| (whole, Some(fraction)));

    let mut parts = whole.split(':');
    let first: u64 = parts.next()?.parse().ok()?;
    let second: u64 = parts.next()?.parse().ok()?;
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }

    let (hours, minutes, seconds, extra_nanos) = match third {
        Some(third) if fraction.is_none() && third.len() <= 2 => {
            (0, first, second, third.parse::<u64>().ok()? * 10_000_000)
        }
        Some(third) => (first, second, third.parse::<u64>().ok()?, 0),
        None => (0, first, second, 0),
    };

    let nanos = fraction.map_or(0, |fraction| {
        let digits: String = fraction.chars().take(9).collect();
        if digits.is_empty() {
            0
        } else {
            digits.parse::<u64>().unwrap_or(0) * 10u64.pow(9 - digits.len() as u32)
        }
    });

    Some(
        Duration::from_secs(hours * 3600 + minutes * 60 + seconds)
            + Duration::from_nanos(extra_nanos)
            + Duration::from_nanos(nanos),
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiTrack {
    duration: Option<f64>,
    instrumental: Option<bool>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

impl ApiTrack {
    fn has_lyrics(&self) -> bool {
        self.instrumental.unwrap_or(false)
            || self
                .synced_lyrics
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
            || self
                .plain_lyrics
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    }

    fn into_lyrics(self) -> Lyrics {
        Lyrics {
            synced: parse_lrc(self.synced_lyrics.as_deref().unwrap_or_default()),
            plain: self
                .plain_lyrics
                .as_deref()
                .map(parse_plain)
                .unwrap_or_default(),
            instrumental: self.instrumental.unwrap_or(false),
        }
    }
}

fn rank(track: &ApiTrack, wanted: Option<f64>) -> (u8, u64) {
    let kind = if track
        .synced_lyrics
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        0
    } else if track
        .plain_lyrics
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        1
    } else {
        2
    };
    let diff = match (wanted, track.duration) {
        (Some(wanted), Some(found)) => (wanted - found).abs().round() as u64,
        _ => u64::MAX,
    };
    (kind, diff)
}

#[cfg(feature = "hydrate")]
mod client {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::sync::Arc;

    use gloo_net::http::Request;

    use super::{rank, ApiTrack, Lyrics};
    use crate::{now_ms, NowPlaying};

    const USER_AGENT: &str = concat!(
        "nowplaying-dashboard/",
        env!("CARGO_PKG_VERSION"),
        " (https://github.com/Thukumo/nowplaying)"
    );
    const EMPTY_TTL_MS: f64 = 60_000.0;
    const MAX_CACHE_ENTRIES: usize = 128;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct LyricsTrack {
        artist: String,
        title: String,
        album: String,
        length: Option<i64>,
    }

    impl LyricsTrack {
        pub(crate) fn from_nowplaying(track: &NowPlaying) -> Self {
            Self {
                artist: track.artist.clone(),
                title: track.title.clone(),
                album: track.album.clone().unwrap_or_default(),
                length: track.length,
            }
        }

        fn key(&self) -> String {
            format!(
                "{}\u{1f}{}\u{1f}{}\u{1f}{}",
                self.artist,
                self.title,
                self.album,
                self.length.unwrap_or_default()
            )
        }
    }

    struct CacheEntry {
        fetched_at: f64,
        lyrics: Option<Arc<Lyrics>>,
    }

    thread_local! {
        static CACHE: RefCell<HashMap<String, CacheEntry>> = RefCell::new(HashMap::new());
        static RETRY_UNTIL: Cell<Option<f64>> = const { Cell::new(None) };
    }

    pub(crate) async fn fetch(track: LyricsTrack) -> Option<Arc<Lyrics>> {
        let key = track.key();
        if let Some(entry) = cached(&key) {
            if entry.lyrics.is_some() || now_ms() - entry.fetched_at < EMPTY_TTL_MS {
                return entry.lyrics;
            }
        }
        if retry_limited() {
            return None;
        }

        let lyrics = network(&track).await.map(Arc::new);
        store(key, lyrics.clone());
        lyrics
    }

    fn cached(key: &str) -> Option<CacheEntry> {
        CACHE.with(|cache| {
            cache.borrow().get(key).map(|entry| CacheEntry {
                fetched_at: entry.fetched_at,
                lyrics: entry.lyrics.clone(),
            })
        })
    }

    fn store(key: String, lyrics: Option<Arc<Lyrics>>) {
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(&key) {
                cache.clear();
            }
            cache.insert(
                key,
                CacheEntry {
                    fetched_at: now_ms(),
                    lyrics,
                },
            );
        });
    }

    fn retry_limited() -> bool {
        RETRY_UNTIL.with(|until| until.get().is_some_and(|until| now_ms() < until))
    }

    fn note_retry_after(headers: &gloo_net::http::Headers) {
        let seconds = headers
            .get("retry-after")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(60);
        RETRY_UNTIL.with(|until| {
            until.set(Some(now_ms() + (seconds + 2) as f64 * 1000.0));
        });
    }

    async fn network(track: &LyricsTrack) -> Option<Lyrics> {
        let mut fallback = None;

        if let Some(length) = track.length {
            let mut params = vec![
                ("artist_name", track.artist.clone()),
                ("track_name", track.title.clone()),
            ];
            if !track.album.is_empty() {
                params.push(("album_name", track.album.clone()));
            }
            params.push(("duration", length.to_string()));

            let response = Request::get("https://lrclib.net/api/get")
                .query(params)
                .header("Lrclib-Client", USER_AGENT)
                .send()
                .await
                .ok()?;
            if response.status() == 429 {
                note_retry_after(&response.headers());
                return fallback;
            }
            if response.status() == 200 {
                let api_track: ApiTrack = response.json().await.ok()?;
                if api_track.has_lyrics() {
                    return Some(api_track.into_lyrics());
                }
                fallback = Some(api_track.into_lyrics());
            }
        }

        let params = vec![
            ("track_name", track.title.clone()),
            ("artist_name", track.artist.clone()),
        ];
        let response = Request::get("https://lrclib.net/api/search")
            .query(params)
            .header("Lrclib-Client", USER_AGENT)
            .send()
            .await
            .ok()?;
        if response.status() == 429 {
            note_retry_after(&response.headers());
            return fallback;
        }
        if response.status() != 200 {
            return fallback;
        }
        let results: Vec<ApiTrack> = response.json().await.ok()?;
        let wanted = track.length.map(|duration| duration as f64);
        let best = results
            .into_iter()
            .filter(ApiTrack::has_lyrics)
            .min_by(|left, right| rank(left, wanted).cmp(&rank(right, wanted)));

        best.map(ApiTrack::into_lyrics).or(fallback)
    }
}

#[cfg(feature = "hydrate")]
pub(crate) use client::{fetch, LyricsTrack};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc() {
        let lines = parse_lrc("[ar:Someone]\n[00:01.50]hello\n[00:03:25][00:04.00]world\n");
        assert_eq!(lines.len(), 3);
        assert!((lines[0].at - 1.5).abs() < f64::EPSILON);
        assert!((lines[1].at - 3.25).abs() < f64::EPSILON);
        assert_eq!(lines[2].text, "world");
    }

    #[test]
    fn picks_current_line() {
        let lyrics = Lyrics {
            synced: parse_lrc("[00:02.00]first\n[00:05.50]second\n[00:09.00]third\n"),
            plain: Vec::new(),
            instrumental: false,
        };
        assert_eq!(lyrics.line_at(1.0), None);
        assert_eq!(lyrics.line_at(3.0), Some(0));
        assert_eq!(lyrics.line_at(9.5), Some(2));
        let view = lyrics.view_at(6.0, Some(12));
        assert_eq!(view.current.as_deref(), Some("second"));
        assert_eq!(view.previous.as_deref(), Some("first"));
        assert_eq!(view.next.as_deref(), Some("third"));
    }
}
