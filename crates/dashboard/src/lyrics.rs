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
    /// Word start offsets (seconds after `at`) and their character counts.
    /// Empty when the line has no usable word timings.
    words: Vec<Word>,
    /// Line end relative to `at`, when the source provides it (`lyricsfile`).
    end: Option<f64>,
}

#[derive(Clone)]
struct Word {
    offset: f64,
    chars: usize,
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

    /// A successful response that carries no lyrics at all.
    const fn is_empty(&self) -> bool {
        !self.instrumental && self.synced.is_empty() && self.plain.is_empty()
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
            // With word timings we know the exact sung character count. Without
            // them the UI falls back to the line-level `progress`.
            let sung = if line.words.is_empty() {
                None
            } else {
                Some(sung_chars(
                    (position - line.at).max(0.0),
                    &line.words,
                    line.end,
                ))
            };

            return LyricView {
                previous: index.checked_sub(1).map(|i| self.synced[i].text.clone()),
                current: Some(line.text.clone()),
                next: self.synced.get(index + 1).map(|next| next.text.clone()),
                instrumental: false,
                progress,
                sung,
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
                sung: None,
            };
        }

        LyricView::default()
    }
}

/// How many characters of `text` are sung at `position` (seconds after the
/// line start), using word start offsets. A word is filled proportionally over
/// the gap to the next word; the last word uses the line end when the source
/// provides one (`lyricsfile`), otherwise a short fixed fill.
fn sung_chars(position: f64, words: &[Word], line_end: Option<f64>) -> usize {
    const LAST_WORD_FILL_SECS: f64 = 0.5;

    let mut total = 0;
    for (index, word) in words.iter().enumerate() {
        let end = words.get(index + 1).map_or_else(
            || {
                line_end.map_or(word.offset + LAST_WORD_FILL_SECS, |end| {
                    end.max(word.offset)
                })
            },
            |next| next.offset,
        );
        if position >= end {
            total += word.chars;
        } else if position > word.offset {
            let span = (end - word.offset).max(0.01);
            let fraction = ((position - word.offset) / span).clamp(0.0, 1.0);
            total += (word.chars as f64 * fraction).floor() as usize;
            break;
        } else {
            break;
        }
    }
    total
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
        let content = rest.trim();
        if content.is_empty() || stamps.is_empty() {
            continue;
        }

        // Word tags are relative to the line's first timestamp. A line with
        // several `[mm:ss.xx]` stamps (a repeated chorus line) reuses the same
        // relative word offsets.
        let (line_text, words) = split_word_timings(content, stamps[0]);
        for at in stamps {
            lines.push(LrcLine {
                at,
                text: line_text.clone(),
                words: words.clone(),
                end: None,
            });
        }
    }

    lines.sort_by(|left, right| left.at.total_cmp(&right.at));
    lines.dedup_by(|left, right| {
        (left.at - right.at).abs() < f64::EPSILON && left.text == right.text
    });
    lines
}

/// Parse LRCLIB's `lyricsfile` YAML into the same line model as LRC.
///
/// The file contains `lines[].words[].start_ms`. Word timings are only kept
/// when a line has at least two segments and the segments reconstruct the
/// displayed text exactly; otherwise the line falls back to line-level
/// progress. This matters because some submissions mark a whole line as a
/// single "word", which carries no per-word information.
fn parse_lyricsfile(text: &str) -> Option<Vec<LrcLine>> {
    let docs = yaml_rust2::YamlLoader::load_from_str(text).ok()?;
    let lines = docs.first()?["lines"].as_vec()?;
    let mut out = Vec::with_capacity(lines.len());

    for line in lines {
        let Some(line_text) = line["text"].as_str() else {
            continue;
        };
        let Some(start_ms) = line["start_ms"].as_i64() else {
            continue;
        };
        let end = line["end_ms"]
            .as_i64()
            .map(|end| (end - start_ms).max(0) as f64 / 1000.0);

        let mut words = Vec::new();
        let mut joined = String::new();
        if let Some(raw_words) = line["words"].as_vec() {
            for word in raw_words {
                let Some(word_text) = word["text"].as_str() else {
                    continue;
                };
                let Some(word_start) = word["start_ms"].as_i64() else {
                    continue;
                };
                words.push(Word {
                    offset: (word_start - start_ms).max(0) as f64 / 1000.0,
                    chars: word_text.chars().count(),
                });
                joined.push_str(word_text);
            }
        }

        if words.len() < 2 || joined != line_text {
            words.clear();
        }

        out.push(LrcLine {
            at: start_ms as f64 / 1000.0,
            text: line_text.to_string(),
            words,
            end,
        });
    }

    Some(out)
}
/// Split a line into plain text and `<mm:ss.xx>`-tagged word segments.
///
/// The returned offsets are relative to `anchor`, the line's first timestamp.
/// Untagged text before the first tag starts at offset zero; text between a
/// tag and the next tag belongs to that tag. A malformed tag contributes its
/// text but no timing.
fn split_word_timings(content: &str, anchor: f64) -> (String, Vec<Word>) {
    let mut text = String::with_capacity(content.len());
    let mut words: Vec<Word> = Vec::new();
    let mut saw_tag = false;
    let mut rest = content;

    while let Some(open) = rest.find('<') {
        let (plain, tail) = rest.split_at(open);
        if !plain.is_empty() {
            let plain = sanitize_segment(plain);
            text.push_str(&plain);
            if saw_tag {
                if let Some(last) = words.last_mut() {
                    last.chars += plain.chars().count();
                }
            } else {
                words.push(Word {
                    offset: 0.0,
                    chars: plain.chars().count(),
                });
            }
        }

        let Some(close) = tail.find('>') else {
            // Not a tag after all; keep the rest as ordinary text.
            let plain = sanitize_segment(tail);
            text.push_str(&plain);
            if let Some(last) = words.last_mut() {
                last.chars += plain.chars().count();
            }
            rest = "";
            break;
        };
        let at = parse_timestamp(&tail[1..close]);
        rest = &tail[close + 1..];

        let next = rest.find('<').unwrap_or(rest.len());
        let (segment, remainder) = rest.split_at(next);
        let segment = sanitize_segment(segment);
        text.push_str(&segment);
        let chars = segment.chars().count();

        if let Some(at) = at {
            words.push(Word {
                offset: at.as_secs_f64() - anchor,
                chars,
            });
            saw_tag = true;
        } else if let Some(last) = words.last_mut() {
            last.chars += chars;
        } else {
            words.push(Word { offset: 0.0, chars });
        }
        rest = remainder;
    }

    if !rest.is_empty() {
        let plain = sanitize_segment(rest);
        text.push_str(&plain);
        if let Some(last) = words.last_mut() {
            last.chars += plain.chars().count();
        }
    }

    if !saw_tag {
        // No usable word timings: let the UI use line-level progress.
        words.clear();
    }
    (text, words)
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Sanitise a word segment without trimming, so character counts in the
/// concatenated line still line up with the highlight offsets.
fn sanitize_segment(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

/// Parse an LRC timestamp such as `mm:ss.xx` or `mm:ss` into a [`Duration`].
///
/// There is a known ambiguity in the three-part form. `[00:03:25]` fits both
/// `hh:mm:ss` (3 m 25 s) and the old LRC dialect `mm:ss:xx` where the last
/// field is centiseconds (3.25 s). When the third field has at most two digits
/// and there is no fractional part we deliberately choose the legacy
/// `mm:ss:xx` reading, matching the files that use it. As a consequence a true
/// `hh:mm:ss` timestamp whose seconds field is two digits and which has no
/// fraction cannot be expressed; write it with a fraction (for example
/// `[00:03:25.00]`) to get the hours interpretation. Tags that do not match
/// either shape are ignored by [`parse_lrc`].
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
        // Legacy LRC dialect: `[mm:ss:xx]` with centiseconds in the last
        // field. See the doc comment for the `hh:mm:ss` ambiguity.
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
    #[serde(default)]
    has_word_sync: Option<bool>,
    #[serde(default)]
    lyricsfile: Option<String>,
}

impl ApiTrack {
    fn has_word_lyrics(&self) -> bool {
        self.has_word_sync.unwrap_or(false)
            && self
                .lyricsfile
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    }

    fn has_lyrics(&self) -> bool {
        self.instrumental.unwrap_or(false)
            || self.has_word_lyrics()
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
        let synced = if self.has_word_lyrics() {
            self.lyricsfile
                .as_deref()
                .and_then(parse_lyricsfile)
                .filter(|lines| !lines.is_empty())
        } else {
            None
        };
        Lyrics {
            synced: synced
                .unwrap_or_else(|| parse_lrc(self.synced_lyrics.as_deref().unwrap_or_default())),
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
    let kind = if track.has_word_lyrics() {
        0
    } else if track
        .synced_lyrics
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        1
    } else if track
        .plain_lyrics
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
    {
        2
    } else {
        3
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
    use std::time::Duration;

    use gloo_net::http::Request;
    use leptos::leptos_dom::helpers::{set_timeout_with_handle, TimeoutHandle};
    use web_sys::{AbortController, AbortSignal};

    use super::{rank, ApiTrack, Lyrics};
    use crate::{now_ms, NowPlaying};

    const USER_AGENT: &str = concat!(
        "nowplaying-dashboard/",
        env!("CARGO_PKG_VERSION"),
        " (https://github.com/Thukumo/nowplaying)"
    );
    /// A definitive "LRCLIB has no lyrics" answer is re-checked after this
    /// long, so a track that gains lyrics later is picked up while it plays.
    const EMPTY_TTL_MS: f64 = 60_000.0;
    /// First delay after a transient failure; doubled on every further failure.
    const RETRY_BASE_MS: f64 = 5_000.0;
    /// Upper bound for the exponential backoff between transient retries.
    const RETRY_CAP_MS: f64 = 60_000.0;
    /// Hard deadline for one whole LRCLIB attempt (both endpoints). Without it
    /// a pending browser fetch would leave `IN_FLIGHT` set forever and the
    /// first-load spinner would never resolve.
    const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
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

    /// What a fetch attempt learned about a track.
    #[derive(Clone)]
    enum Cached {
        /// Lyrics are available; kept for the whole session. LRCLIB
        /// corrections are rare, so this is intentionally unbounded in time;
        /// add a TTL here later if stale lyrics ever become a problem.
        Lyrics(Arc<Lyrics>),
        /// LRCLIB answered successfully but has nothing; re-check after the TTL.
        Empty,
        /// Transient failure; allow a retry once `retry_at` has passed.
        Failed { failures: u32, retry_at: f64 },
    }

    struct CacheEntry {
        fetched_at: f64,
        value: Cached,
    }

    /// Result of a fetch attempt, used to drive the lyric panel.
    pub(crate) enum Outcome {
        /// A definitive answer was cached: `Some` lyrics, or `None` for
        /// "LRCLIB has no lyrics".
        Settled(Option<Arc<Lyrics>>),
        /// A transient failure was cached; the track will be retried later.
        Retry,
    }

    /// Marker for a transient LRCLIB failure (network error, non-200, bad
    /// JSON or HTTP 429).
    struct Transient;

    thread_local! {
        static CACHE: RefCell<HashMap<String, CacheEntry>> = RefCell::new(HashMap::new());
        static RETRY_UNTIL: Cell<Option<f64>> = const { Cell::new(None) };
        static IN_FLIGHT: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// Cheap gate for the 1 s polling effect: is a network request worth
    /// starting right now? This avoids spawning a task every second while a
    /// fresh cache entry or a retry backoff still applies.
    ///
    /// Retry policy per track:
    /// - lyrics cached: never fetch again.
    /// - successful empty: re-check after [`EMPTY_TTL_MS`].
    /// - transient failure: retry with exponential backoff (5 s, 10 s, 20 s,
    ///   40 s, then 60 s); HTTP 429 additionally sets the endpoint-wide
    ///   `Retry-After` gate below.
    pub(crate) fn should_fetch(track: &LyricsTrack) -> bool {
        let key = track.key();
        if IN_FLIGHT.with(|slot| slot.borrow().as_deref() == Some(key.as_str())) {
            return false;
        }
        // A 429 applies to LRCLIB as a whole, not just this track.
        if retry_limited() {
            return false;
        }
        match cached(&key) {
            Some(entry) => match entry.value {
                Cached::Lyrics(_) => false,
                Cached::Empty => now_ms() - entry.fetched_at >= EMPTY_TTL_MS,
                Cached::Failed { retry_at, .. } => now_ms() >= retry_at,
            },
            None => true,
        }
    }

    pub(crate) async fn fetch(track: LyricsTrack) -> Outcome {
        let key = track.key();
        note_in_flight(&key);

        let outcome = match network(&track).await {
            Ok(Some(lyrics)) if !lyrics.is_empty() => {
                let lyrics = Arc::new(lyrics);
                store(key.clone(), Cached::Lyrics(Arc::clone(&lyrics)));
                Outcome::Settled(Some(lyrics))
            }
            Ok(_) => {
                store(key.clone(), Cached::Empty);
                Outcome::Settled(None)
            }
            Err(Transient) => {
                store_failure(key.clone());
                Outcome::Retry
            }
        };

        clear_in_flight(&key);
        outcome
    }

    /// A definitive answer already in the cache, so a revisited track can be
    /// shown immediately without a round-trip.
    pub(crate) enum CachedAnswer {
        Lyrics(Arc<Lyrics>),
        Empty,
    }

    pub(crate) fn cached_answer(track: &LyricsTrack) -> Option<CachedAnswer> {
        match cached(&track.key()).map(|entry| entry.value) {
            Some(Cached::Lyrics(lyrics)) => Some(CachedAnswer::Lyrics(lyrics)),
            Some(Cached::Empty) => Some(CachedAnswer::Empty),
            Some(Cached::Failed { .. }) | None => None,
        }
    }

    fn cached(key: &str) -> Option<CacheEntry> {
        CACHE.with(|cache| {
            cache.borrow().get(key).map(|entry| CacheEntry {
                fetched_at: entry.fetched_at,
                value: entry.value.clone(),
            })
        })
    }

    fn store(key: String, value: Cached) {
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(&key) {
                // Evict only the least recently fetched track instead of
                // dropping the whole cache and re-querying everything.
                let oldest = cache
                    .iter()
                    .min_by(|left, right| left.1.fetched_at.total_cmp(&right.1.fetched_at))
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    cache.remove(&oldest);
                }
            }
            cache.insert(
                key,
                CacheEntry {
                    fetched_at: now_ms(),
                    value,
                },
            );
        });
    }

    /// Record a transient failure, keeping the per-track failure count so the
    /// backoff grows until it reaches [`RETRY_CAP_MS`].
    fn store_failure(key: String) {
        let failures =
            CACHE.with(
                |cache| match cache.borrow().get(&key).map(|entry| &entry.value) {
                    Some(Cached::Failed { failures, .. }) => failures.saturating_add(1),
                    _ => 1,
                },
            );
        store(
            key,
            Cached::Failed {
                failures,
                retry_at: now_ms() + retry_delay(failures),
            },
        );
    }

    /// 5 s, 10 s, 20 s, 40 s, then 60 s for any further failure.
    fn retry_delay(failures: u32) -> f64 {
        let exponent = failures.saturating_sub(1).min(4);
        (RETRY_BASE_MS * f64::from(1u32 << exponent)).min(RETRY_CAP_MS)
    }

    fn note_in_flight(key: &str) {
        IN_FLIGHT.with(|slot| *slot.borrow_mut() = Some(key.to_string()));
    }

    /// Clear the slot only if it still belongs to this fetch, so a stale task
    /// finishing late cannot unblock a newer track's fetch.
    fn clear_in_flight(key: &str) {
        IN_FLIGHT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_deref() == Some(key) {
                *slot = None;
            }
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

    /// Query LRCLIB with a shared deadline. `Ok(None)` is a definitive "no
    /// lyrics"; `Err(Transient)` means network trouble, a non-200 response,
    /// bad JSON, a 429 or the timeout firing.
    async fn network(track: &LyricsTrack) -> Result<Option<Lyrics>, Transient> {
        let controller = AbortController::new().map_err(|_| Transient)?;
        let signal = controller.signal();
        // If the timer cannot be armed, continue without a deadline instead of
        // failing the fetch outright.
        let timeout = abort_after_timeout(&controller);

        let result = network_with_signal(track, &signal).await;

        // Cancel the timer when the request finishes first. This is safe even
        // if it already fired.
        if let Some(timeout) = timeout {
            timeout.clear();
        }
        result
    }

    /// Abort both requests after [`REQUEST_TIMEOUT`]. The caller must
    /// [`TimeoutHandle::clear`] the handle on completion; it has no `Drop`.
    fn abort_after_timeout(controller: &AbortController) -> Option<TimeoutHandle> {
        let controller = controller.clone();
        set_timeout_with_handle(move || controller.abort(), REQUEST_TIMEOUT).ok()
    }

    async fn network_with_signal(
        track: &LyricsTrack,
        signal: &AbortSignal,
    ) -> Result<Option<Lyrics>, Transient> {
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
                .abort_signal(Some(signal))
                .send()
                .await;

            match response {
                // 429 is endpoint-wide: abort instead of trying search.
                Ok(response) if response.status() == 429 => {
                    note_retry_after(&response.headers());
                    return Err(Transient);
                }
                Ok(response) if response.status() == 200 => {
                    let api_track: ApiTrack = response.json().await.map_err(|_| Transient)?;
                    // A word-sync entry is the best possible result.
                    if api_track.has_word_lyrics() {
                        return Ok(Some(api_track.into_lyrics()));
                    }
                    if api_track.has_lyrics() {
                        // Keep line-level lyrics as a fallback, but still try
                        // search: another submission of the same track may
                        // carry word sync.
                        fallback = Some(api_track.into_lyrics());
                    }
                }
                // Other statuses and transport errors fall through to search;
                // the whole attempt is only transient if search fails too.
                _ => {}
            }
        }

        let params = vec![
            ("track_name", track.title.clone()),
            ("artist_name", track.artist.clone()),
        ];
        let response = match Request::get("https://lrclib.net/api/search")
            .query(params)
            .header("Lrclib-Client", USER_AGENT)
            .abort_signal(Some(signal))
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return settle(fallback),
        };
        if response.status() == 429 {
            note_retry_after(&response.headers());
            return settle(fallback);
        }
        if response.status() != 200 {
            return settle(fallback);
        }
        let results: Vec<ApiTrack> = match response.json().await {
            Ok(results) => results,
            Err(_) => return settle(fallback),
        };
        let wanted = track.length.map(|duration| duration as f64);
        let best = results
            .into_iter()
            .filter(ApiTrack::has_lyrics)
            .min_by(|left, right| rank(left, wanted).cmp(&rank(right, wanted)));

        Ok(best.map(ApiTrack::into_lyrics).or(fallback))
    }

    /// Use already-fetched lyrics when a later request fails, so a 429 or a
    /// transient search error does not hide the line-level result.
    fn settle(fallback: Option<Lyrics>) -> Result<Option<Lyrics>, Transient> {
        fallback.map_or(Err(Transient), |lyrics| Ok(Some(lyrics)))
    }
}

#[cfg(feature = "hydrate")]
pub(crate) use client::{cached_answer, fetch, should_fetch, CachedAnswer, LyricsTrack, Outcome};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_with_line_level_timestamps() {
        let lines = parse_lrc("[ar:Someone]\n[00:01.50]hello\n[00:03:25][00:04.00]world\n");
        assert_eq!(lines.len(), 3);
        assert!((lines[0].at - 1.5).abs() < f64::EPSILON);
        // `[00:03:25]` uses the legacy centisecond dialect, see below.
        assert!((lines[1].at - 3.25).abs() < f64::EPSILON);
        assert_eq!(lines[2].text, "world");
    }

    #[test]
    fn parses_timestamp_mm_ss_fraction() {
        assert_eq!(
            parse_timestamp("00:01.50"),
            Some(Duration::from_millis(1_500))
        );
        assert_eq!(
            parse_timestamp("03:04.25"),
            Some(Duration::from_millis(184_250))
        );
        assert_eq!(parse_timestamp("00:00"), Some(Duration::from_secs(0)));
    }

    #[test]
    fn parses_timestamp_legacy_centiseconds() {
        // Old LRC dialect: `[mm:ss:xx]` where the last field is centiseconds.
        assert_eq!(
            parse_timestamp("00:03:25"),
            Some(Duration::from_millis(3_250))
        );
        assert_eq!(
            parse_timestamp("01:02:99"),
            Some(Duration::from_millis(62_990))
        );
    }

    #[test]
    fn three_part_timestamp_without_fraction_is_legacy() {
        // `[01:02:03]` is intentionally `mm:ss:xx` (62.03 s), not `hh:mm:ss`
        // (3723 s). This is the documented ambiguity of the legacy dialect;
        // add a fraction to get the hours interpretation instead.
        assert_eq!(
            parse_timestamp("01:02:03"),
            Some(Duration::from_millis(62_030))
        );
    }

    #[test]
    fn parses_timestamp_hours_with_fraction() {
        assert_eq!(
            parse_timestamp("01:02:03.50"),
            Some(Duration::from_millis(3_723_500))
        );
        assert_eq!(
            parse_timestamp("00:00:00.25"),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn ignores_invalid_timestamp_tags() {
        assert_eq!(parse_timestamp("ar:Someone"), None);
        assert_eq!(parse_timestamp(""), None);
        assert_eq!(parse_timestamp("1:2:3:4"), None);
        assert_eq!(parse_timestamp("00:xx"), None);
        assert_eq!(parse_timestamp("-1:02"), None);

        let lines = parse_lrc("[ar:Someone]\n[00:xx]bad\n[99:99:99:99]also bad\n");
        assert!(lines.is_empty());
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
        assert_eq!(view.sung, None);
    }

    #[test]
    fn parses_word_timings() {
        let lines = parse_lrc("[00:10.00]<00:10.00>Hello <00:10.50>world\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].words[0].chars, 6); // "Hello "
        assert!((lines[0].words[0].offset - 0.0).abs() < f64::EPSILON);
        assert_eq!(lines[0].words[1].chars, 5); // "world"
        assert!((lines[0].words[1].offset - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn word_timings_drive_the_sung_count() {
        let lyrics = Lyrics {
            synced: parse_lrc("[00:10.00]<00:10.00>Hello <00:10.50>world\n"),
            plain: Vec::new(),
            instrumental: false,
        };

        let view = lyrics.view_at(10.25, Some(20));
        assert_eq!(view.current.as_deref(), Some("Hello world"));
        assert_eq!(view.sung, Some(3)); // half of "Hello "

        let view = lyrics.view_at(10.5, Some(20));
        assert_eq!(view.sung, Some(6)); // "Hello "

        let view = lyrics.view_at(10.75, Some(20));
        assert_eq!(view.sung, Some(8)); // "Hello wo"

        let view = lyrics.view_at(11.0, Some(20));
        assert_eq!(view.sung, Some(11)); // "Hello world"
    }

    #[test]
    fn repeated_line_timestamps_reuse_word_offsets() {
        let lines = parse_lrc("[00:01.00][00:05.00]<00:01.50>a<00:02.00>b\n");
        assert_eq!(lines.len(), 2);
        assert!((lines[0].at - 1.0).abs() < f64::EPSILON);
        assert!((lines[1].at - 5.0).abs() < f64::EPSILON);
        for line in &lines {
            assert_eq!(line.words.len(), 2);
            assert!((line.words[0].offset - 0.5).abs() < f64::EPSILON);
            assert!((line.words[1].offset - 1.0).abs() < f64::EPSILON);
        }
    }

    #[test]
    fn malformed_word_tags_keep_text_and_fall_back() {
        let lines = parse_lrc("[00:01.00]Hello <bad>world\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Hello world");
        assert!(lines[0].words.is_empty());
    }

    const WORD_YAML: &str = "\
version: '1.0'
metadata:
  title: test
  artist: test
  duration_ms: 20000
  instrumental: false
lines:
- text: Hello world
  start_ms: 10000
  end_ms: 12000
  words:
  - text: 'Hello '
    start_ms: 10000
  - text: world
    start_ms: 11500
";

    fn api_track(
        synced: Option<&str>,
        has_word_sync: bool,
        lyricsfile: Option<&str>,
        duration: Option<f64>,
    ) -> ApiTrack {
        ApiTrack {
            duration,
            instrumental: None,
            plain_lyrics: None,
            synced_lyrics: synced.map(str::to_string),
            has_word_sync: Some(has_word_sync),
            lyricsfile: lyricsfile.map(str::to_string),
        }
    }

    #[test]
    fn parses_lyricsfile_words() {
        let lines = parse_lyricsfile(WORD_YAML).expect("valid lyricsfile");
        assert_eq!(lines.len(), 1);
        assert!((lines[0].at - 10.0).abs() < f64::EPSILON);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[0].end, Some(2.0));
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].words[0].chars, 6); // "Hello "
        assert!((lines[0].words[0].offset - 0.0).abs() < f64::EPSILON);
        assert_eq!(lines[0].words[1].chars, 5); // "world"
        assert!((lines[0].words[1].offset - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn lyricsfile_word_timings_drive_the_sung_count() {
        let lyrics = Lyrics {
            synced: parse_lyricsfile(WORD_YAML).expect("valid lyricsfile"),
            plain: Vec::new(),
            instrumental: false,
        };

        assert_eq!(lyrics.view_at(10.0, Some(20)).sung, Some(0));
        assert_eq!(lyrics.view_at(11.0, Some(20)).sung, Some(4));
        assert_eq!(lyrics.view_at(11.5, Some(20)).sung, Some(6));
        assert_eq!(lyrics.view_at(11.75, Some(20)).sung, Some(8));
        assert_eq!(lyrics.view_at(12.0, Some(20)).sung, Some(11));
    }

    #[test]
    fn single_word_lines_fall_back_to_line_progress() {
        let yaml = "\
lines:
- text: whole line
  start_ms: 0
  end_ms: 3000
  words:
  - text: whole line
    start_ms: 0
";
        let lines = parse_lyricsfile(yaml).expect("valid lyricsfile");
        assert_eq!(lines[0].text, "whole line");
        assert_eq!(lines[0].end, Some(3.0));
        assert!(lines[0].words.is_empty());
    }

    #[test]
    fn invalid_lyricsfile_is_rejected() {
        assert!(parse_lyricsfile("lines: [").is_none());
        assert!(parse_lyricsfile("").is_none());
    }

    #[test]
    fn rank_prefers_word_sync_entries() {
        let line = api_track(Some("[00:10.00]Hello"), false, None, Some(10.0));
        let word = api_track(Some("[00:10.00]Hello"), true, Some(WORD_YAML), Some(10.0));
        assert!(rank(&word, Some(10.0)) < rank(&line, Some(10.0)));
    }

    #[test]
    fn into_lyrics_uses_lyricsfile_when_available() {
        let track = api_track(
            Some("[00:10.00]fallback"),
            true,
            Some(WORD_YAML),
            Some(20.0),
        );
        let lyrics = track.into_lyrics();
        assert_eq!(lyrics.synced.len(), 1);
        assert_eq!(lyrics.synced[0].text, "Hello world");
        assert_eq!(lyrics.synced[0].words.len(), 2);
    }
}
