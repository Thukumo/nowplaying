//! Shared view code for the nowplaying dashboard.
//!
//! The same [`App`] component is rendered on the server (`ssr` feature) and
//! hydrated in the browser (`hydrate` feature). The dashboard data is loaded
//! through a [`Resource`], which Leptos serializes into the SSR response and
//! reuses during hydration instead of fetching it a second time.
//!
//! Views are built with the builder API rather than the `view!` macro.

use leptos::html::{
    a, body, dd, div, dl, dt, h1, h2, head, html, li, meta, p, span, style, title, ul,
};
use leptos::prelude::*;
use leptos::tachys::html::doctype;
use leptos::tachys::view::any_view::AnyView;
use nowplaying_api::{Listen, NowPlaying};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
mod lyrics;

#[cfg(feature = "hydrate")]
fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map_or(0.0, |performance| performance.now())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LyricView {
    pub previous: Option<String>,
    pub current: Option<String>,
    pub next: Option<String>,
    pub instrumental: bool,
    pub progress: f64,
    /// Exact number of sung characters in `current`, derived from the LRC
    /// `<mm:ss.xx>` word timings. None when the line has no word timings, in
    /// which case `progress` is used as a character-count approximation.
    #[serde(default)]
    pub sung: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DashboardData {
    pub nowplaying: Option<NowPlaying>,
    pub listens: Vec<Listen>,
}

/// Format a unix timestamp as a JST date-time string.
#[allow(clippy::many_single_char_names)]
fn fmt_jst(unix: i64) -> String {
    const JST: i64 = 9 * 3600;
    let secs = unix + JST;
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);
    let (h, m, s) = (time / 3600, (time % 3600) / 60, time % 60);
    let (y, mth, d) = civil_from_days(days);
    format!("{y:04}-{mth:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

/// Convert days since 1970-01-01 to a (year, month, day) triple (Howard Hinnant's algorithm).
#[allow(clippy::many_single_char_names, clippy::missing_const_for_fn)]
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `artist - title (album)`, optionally wrapped in a link.
fn track_label(
    artist: String,
    title: String,
    album: Option<String>,
    origin_url: Option<&str>,
) -> AnyView {
    let label = (artist, " - ", title, album.map(|album| (" (", album, ")")));

    if let Some(url) =
        origin_url.filter(|url| url.starts_with("http://") || url.starts_with("https://"))
    {
        a().href(url)
            .target("_blank")
            .rel("noopener noreferrer")
            .child(label)
            .into_any()
    } else {
        label.into_any()
    }
}

#[allow(clippy::cast_precision_loss)]
fn now_playing_view(
    nowplaying: Option<NowPlaying>,
    position: RwSignal<f64>,
    position_ready: RwSignal<bool>,
) -> AnyView {
    let initial_position = nowplaying
        .as_ref()
        .and_then(|nowplaying| nowplaying.position)
        .unwrap_or(0.0);
    let Some(NowPlaying {
        origin,
        origin_url,
        artist,
        title,
        album,
        length,
        paused,
        updated_at,
        ..
    }) = nowplaying
    else {
        return p().child("Nothing is playing.").into_any();
    };

    // The bar and the lyric highlight share `position_now`. The server position
    // is only the seed for SSR and each 1 s data refresh.
    let bar = length.filter(|length| *length > 0).map(|length| {
        let initial_progress = (initial_position / length as f64).clamp(0.0, 1.0);
        (move || {
            let progress = if position_ready.get() {
                (position.get() / length as f64).clamp(0.0, 1.0)
            } else {
                initial_progress
            };
            div().class("song-progress").child(
                div()
                    .class("song-fill")
                    .attr("style", format!("width:{:.1}%", progress * 100.0)),
            )
        })
        .into_any()
    });

    (
        dl().child((
            dt().child("Track"),
            dd().child(track_label(artist, title, album, origin_url.as_deref())),
            dt().child("Origin"),
            dd().child(origin),
            dt().child("Status"),
            dd().child(if paused { "paused" } else { "playing" }),
            length.map(|length| (dt().child("Length"), dd().child((length.to_string(), "s")))),
            dt().child("Updated"),
            dd().child(fmt_jst(updated_at)),
        )),
        bar,
    )
        .into_any()
}

fn listens_view(listens: Vec<Listen>) -> AnyView {
    ul().child(
        listens
            .into_iter()
            .map(|listen| {
                let Listen {
                    listened_at,
                    artist,
                    title,
                    album,
                    duration,
                    played_seconds,
                    origin,
                    origin_url,
                } = listen;

                let time = played_seconds.map_or_else(
                    || fmt_jst(listened_at).into_any(),
                    |played| {
                        (fmt_jst(listened_at), " 〜 ", fmt_jst(listened_at + played)).into_any()
                    },
                );

                li().child((
                    div().class("listen-time").child(time),
                    div().class("listen-track").child(track_label(
                        artist,
                        title,
                        album,
                        origin_url.as_deref(),
                    )),
                    div().class("listen-meta").child((
                        duration.map(|duration| (duration.to_string(), "s")),
                        duration.map(|_| " · "),
                        origin,
                    )),
                ))
            })
            .collect::<Vec<_>>(),
    )
    .into_any()
}

// Fallback for lines without `<mm:ss.xx>` word timings: approximate the sung
// part by character count from the line-level progress. `lyrics_view` uses the
// exact `LyricView::sung` count when the LRC file provides word timings.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn split_at_progress(text: &str, progress: f64) -> (String, String) {
    let chars: Vec<char> = text.chars().collect();
    let split = ((chars.len() as f64) * progress.clamp(0.0, 1.0)).floor() as usize;
    let split = split.min(chars.len());
    (
        chars[..split].iter().collect(),
        chars[split..].iter().collect(),
    )
}

/// Split a string at a character index (not a byte index).
fn split_at_index(text: &str, index: usize) -> (String, String) {
    let byte = text
        .char_indices()
        .nth(index)
        .map_or(text.len(), |(offset, _)| offset);
    (text[..byte].to_string(), text[byte..].to_string())
}

fn lyrics_view(lyrics: Option<LyricView>) -> AnyView {
    let Some(lyrics) = lyrics else {
        return p().class("lyrics").child("No lyrics").into_any();
    };

    if lyrics.instrumental {
        return p()
            .class("lyrics instrumental")
            .child("♪ Instrumental ♪")
            .into_any();
    }

    let Some(current) = lyrics.current else {
        return p().class("lyrics").child("No lyrics found").into_any();
    };

    let (sung, unsung) = lyrics.sung.map_or_else(
        || split_at_progress(&current, lyrics.progress),
        |index| split_at_index(&current, index),
    );

    div()
        .class("lyrics")
        .child((
            lyrics
                .previous
                .map(|line| p().class("lyric-prev").child(line)),
            p().class("lyric-current").child((
                span().class("lyric-sung").child(sung),
                span().class("lyric-unsung").child(unsung),
            )),
            lyrics.next.map(|line| p().class("lyric-next").child(line)),
        ))
        .into_any()
}

fn lyrics_section(
    lyrics_state: RwSignal<Option<Arc<lyrics::Lyrics>>>,
    loading: RwSignal<bool>,
    nowplaying: Option<NowPlaying>,
    position: RwSignal<f64>,
) -> AnyView {
    let Some(nowplaying) = nowplaying else {
        return p().class("lyrics").child("No lyrics").into_any();
    };
    let length = nowplaying.length;

    (move || {
        if loading.get() {
            return p().class("lyrics").child("Loading lyrics...").into_any();
        }
        let Some(lyrics) = lyrics_state.get() else {
            return p().class("lyrics").child("No lyrics found").into_any();
        };
        lyrics_view(Some(lyrics.view_at(position.get(), length)))
    })
    .into_any()
}

fn dashboard(
    data: DashboardData,
    lyrics_section: AnyView,
    position: RwSignal<f64>,
    position_ready: RwSignal<bool>,
) -> AnyView {
    let DashboardData {
        nowplaying,
        listens,
    } = data;

    (
        h1().child("Now Playing"),
        now_playing_view(nowplaying, position, position_ready),
        h2().child("Lyrics"),
        lyrics_section,
        h2().child("Recent"),
        listens_view(listens),
    )
        .into_any()
}

/// Dashboard body; rendered on the server and hydrated in the browser.
#[allow(clippy::must_use_candidate, clippy::too_many_lines)]
#[component]
pub fn App() -> impl IntoView {
    let data = Resource::new_blocking(|| (), |()| get_dashboard());
    let lyrics_state = RwSignal::new(None::<Arc<lyrics::Lyrics>>);
    let loading_lyrics = RwSignal::new(true);
    let position_now = RwSignal::new(0.0);
    let position_ready = RwSignal::new(false);

    // Lyrics are fetched by the browser directly from LRCLIB. The server never
    // sees or caches lyric text, so it is not a lyrics proxy.
    #[cfg(feature = "hydrate")]
    {
        let last_track = RwSignal::new(None::<lyrics::LyricsTrack>);
        let generation = RwSignal::new(0u64);
        let base_position = RwSignal::new(0.0);
        let base_time = RwSignal::new(0.0);
        let playing = RwSignal::new(false);

        // Read the resource inside an effect (not a free-standing memo), both
        // to fetch lyrics on track changes and to keep the interpolation base
        // in sync with the 1 s server updates.
        Effect::new(move |_| {
            let Some(Ok(data)) = data.get() else {
                return;
            };
            let track = data
                .nowplaying
                .as_ref()
                .map(lyrics::LyricsTrack::from_nowplaying);

            let changed = track != last_track.get_untracked();
            if changed {
                last_track.set(track.clone());
                generation.set(generation.get_untracked().wrapping_add(1));

                // Reuse a cached answer immediately (including when a stale
                // fetch settled after the track changed away and back).
                let cached = track.as_ref().and_then(lyrics::cached_answer);
                lyrics_state.set(match &cached {
                    Some(lyrics::CachedAnswer::Lyrics(lyrics)) => Some(Arc::clone(lyrics)),
                    Some(lyrics::CachedAnswer::Empty) | None => None,
                });
                loading_lyrics.set(track.is_some() && cached.is_none());
            }

            // This effect re-runs on every 1 s data refresh, so gate the fetch
            // instead of spawning a task each tick. A retry is due only while
            // nothing is displayed and the per-track cache/backoff allows it.
            // Background retries keep the current content on screen and never
            // flip the loading indicator back on.
            if let Some(track) = track {
                // A stale fetch may have filled the cache after the generation
                // guard rejected its result (e.g. A -> B -> A). Adopt a cached
                // answer whenever nothing is displayed; a cached "no lyrics"
                // needs no state change.
                if !loading_lyrics.get_untracked() && lyrics_state.get_untracked().is_none() {
                    if let Some(lyrics::CachedAnswer::Lyrics(lyrics)) =
                        lyrics::cached_answer(&track)
                    {
                        lyrics_state.set(Some(lyrics));
                    }
                }

                let retry_due = !changed
                    && !loading_lyrics.get_untracked()
                    && lyrics_state.get_untracked().is_none();
                if (changed || retry_due) && lyrics::should_fetch(&track) {
                    let current = generation.get_untracked();
                    leptos::task::spawn_local(async move {
                        match lyrics::fetch(track).await {
                            lyrics::Outcome::Settled(fetched) => {
                                // Generation guard: a stale result must never
                                // overwrite a newer track.
                                if generation.get_untracked() == current {
                                    lyrics_state.set(fetched);
                                    loading_lyrics.set(false);
                                }
                            }
                            lyrics::Outcome::Retry => {
                                // Stop the initial spinner but keep whatever is
                                // already shown; the gate retries later.
                                if generation.get_untracked() == current {
                                    loading_lyrics.set(false);
                                }
                            }
                        }
                    });
                } else if changed {
                    // Nothing cached and no fetch allowed (for example an
                    // endpoint-wide 429): show "No lyrics found" rather than
                    // spinning until the retry gate opens.
                    loading_lyrics.set(false);
                }
            }

            if let Some(nowplaying) = data.nowplaying {
                let position = nowplaying.position.unwrap_or(0.0);
                base_position.set(position);
                base_time.set(now_ms());
                playing.set(!nowplaying.paused);
                position_now.set(position);
                position_ready.set(true);
            } else {
                playing.set(false);
                position_now.set(0.0);
                position_ready.set(false);
            }
        });

        Effect::new(move |_| {
            let handle = leptos::leptos_dom::helpers::set_interval_with_handle(
                move || {
                    if playing.get_untracked() {
                        let elapsed = (now_ms() - base_time.get_untracked()) / 1000.0;
                        position_now.set(base_position.get_untracked() + elapsed);
                    }
                },
                std::time::Duration::from_millis(33),
            )
            .ok();
            on_cleanup(move || {
                if let Some(handle) = handle {
                    handle.clear();
                }
            });
        });
    }

    // Poll without reloading the page: the resource refetches and `Transition`
    // keeps the current DOM in place while the new data is loaded.
    #[cfg(feature = "hydrate")]
    Effect::new(move |_| {
        let handle = leptos::leptos_dom::helpers::set_interval_with_handle(
            move || data.refetch(),
            std::time::Duration::from_secs(1),
        )
        .ok();
        on_cleanup(move || {
            if let Some(handle) = handle {
                handle.clear();
            }
        });
    });

    Transition(
        TransitionProps::builder()
            .children(ToChildren::to_children(move || {
                move || match data.get() {
                    Some(Ok(data)) => {
                        let section = lyrics_section(
                            lyrics_state,
                            loading_lyrics,
                            data.nowplaying.clone(),
                            position_now,
                        );
                        dashboard(data, section, position_now, position_ready)
                    }
                    Some(Err(error)) => p()
                        .child(format!("nowplaying dashboard: {error}"))
                        .into_any(),
                    None => ().into_any(),
                }
            }))
            .build(),
    )
}

const DASHBOARD_CSS: &str = "\
*,*::before,*::after{box-sizing:border-box}\
html{-webkit-text-size-adjust:100%}\
body{margin:0 auto;padding:1rem;padding-top:max(1rem,env(safe-area-inset-top));padding-left:max(1rem,env(safe-area-inset-left));padding-right:max(1rem,env(safe-area-inset-right));padding-bottom:max(1rem,env(safe-area-inset-bottom));max-width:48rem;font-family:system-ui,-apple-system,\"Segoe UI\",sans-serif;line-height:1.5;overflow-wrap:break-word}\
h1{font-size:1.5rem;margin:0 0 .75rem}\
h2{font-size:1.1rem;margin:1.5rem 0 .5rem}\
dl{display:grid;grid-template-columns:max-content minmax(0,1fr);gap:.25rem .75rem;margin:0}\
dt{color:#666;white-space:nowrap}\
dd{margin:0;overflow-wrap:anywhere}\
a{overflow-wrap:anywhere}\
.song-progress{height:.35rem;width:50%;background:#ddd;margin:.75rem 0}\
.song-fill{height:100%;background:#555}\
.lyrics{margin:.5rem 0;line-height:1.6;overflow-wrap:anywhere}\
.lyrics p{margin:.35rem 0}\
.lyric-prev,.lyric-next{color:#888}\
.lyric-current{font-size:clamp(1.1rem,5vw,1.4rem);font-weight:700}\
.lyric-sung{color:#e91e63}\
.lyric-unsung{color:#999}\
.lyrics.instrumental{color:#666}\
ul{list-style:none;margin:.5rem 0;padding:0}\
li{padding:.5rem 0;border-bottom:1px solid #eee;overflow-wrap:anywhere}\
li:last-child{border-bottom:none}\
.listen-time,.listen-meta{color:#666;font-size:.85rem}\
@media (max-width:40rem){.song-progress{width:100%}}";

/// Full document shell. `HydrationScripts` adds the loader for the WASM build
/// of [`App`], so the page hydrates from the resource data serialized here.
///
/// `build.rs` refuses to build the server without a hydration bundle, so this
/// is never an SSR-only page.
#[allow(clippy::must_use_candidate)]
pub fn shell(options: &LeptosOptions) -> impl IntoView {
    let hydration = HydrationScripts(
        HydrationScriptsProps::builder()
            .options(options.clone())
            .build(),
    )
    .into_any();

    let head = head().child((
        meta().charset("utf-8"),
        meta().attr("name", "viewport").attr(
            "content",
            "width=device-width, initial-scale=1, viewport-fit=cover",
        ),
        title().child("nowplaying"),
        style().child(DASHBOARD_CSS),
        hydration,
    ));
    let body = body().child(App());

    (doctype("html"), html().lang("en").child((head, body)))
}

#[cfg(feature = "ssr")]
struct ServerConfig {
    api_url: String,
    listens_limit: u64,
    client: reqwest::Client,
    cache: std::sync::Mutex<Option<(std::time::Instant, DashboardData)>>,
    fetch_lock: tokio::sync::Mutex<()>,
}

#[cfg(feature = "ssr")]
fn server_config() -> &'static ServerConfig {
    static CONFIG: std::sync::OnceLock<ServerConfig> = std::sync::OnceLock::new();

    CONFIG.get_or_init(|| ServerConfig {
        api_url: std::env::var("NOWPLAYING_API")
            .unwrap_or_else(|_| "https://api-nowplaying.tsukumo.f5.si".to_string()),
        listens_limit: std::env::var("NOWPLAYING_LISTENS_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(25),
        client: reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(8))
            .build()
            .expect("failed to build the nowplaying HTTP client"),
        cache: std::sync::Mutex::new(None),
        fetch_lock: tokio::sync::Mutex::new(()),
    })
}

#[cfg(feature = "ssr")]
#[allow(clippy::cast_precision_loss)]
fn advance_position(data: &mut DashboardData, elapsed: f64) {
    let Some(nowplaying) = data.nowplaying.as_mut() else {
        return;
    };
    if nowplaying.paused {
        return;
    }
    let Some(position) = nowplaying.position.as_mut() else {
        return;
    };

    *position += elapsed;
    if let Some(length) = nowplaying.length.filter(|length| *length > 0) {
        *position = position.min(length as f64);
    }
}

#[cfg(feature = "ssr")]
fn cached_data(config: &ServerConfig) -> Option<DashboardData> {
    let (elapsed, mut data) = {
        let cache = config.cache.lock().unwrap();
        let (at, data) = cache.as_ref()?;
        let elapsed = at.elapsed();
        if elapsed >= std::time::Duration::from_secs(1) {
            return None;
        }
        let data = data.clone();
        drop(cache);
        (elapsed, data)
    };

    // The cache stores the position as of `at`. Advance it by the cache age so
    // a cache hit does not hand the browser a position up to one second old.
    advance_position(&mut data, elapsed.as_secs_f64());
    Some(data)
}

#[cfg(feature = "ssr")]
#[allow(clippy::cast_precision_loss, clippy::option_if_let_else)]
fn playback_position(nowplaying: &NowPlaying) -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64());

    let position = if let Some(position) = nowplaying.position {
        if nowplaying.paused {
            position
        } else {
            position + (now - nowplaying.updated_at as f64)
        }
    } else if nowplaying.paused {
        (nowplaying.updated_at - nowplaying.started_at) as f64
    } else {
        now - nowplaying.started_at as f64
    };

    let position = position.max(0.0);
    nowplaying
        .length
        .map_or(position, |length| position.min(length as f64))
}

/// Load the dashboard data on the server.
///
/// Leptos serializes the resolved resource, so the browser build hydrates with
/// these values and does not call this function again.
#[server(endpoint = "get_dashboard")]
pub async fn get_dashboard() -> Result<DashboardData, ServerFnError> {
    let config = server_config();

    // Coalesce the per-tab polling: concurrent clients share one upstream
    // request per second instead of multiplying the API load.
    if let Some(data) = cached_data(config) {
        return Ok(data);
    }

    // Single-flight: only one request per cache miss talks to the API.
    let _fetch = config.fetch_lock.lock().await;
    if let Some(data) = cached_data(config) {
        return Ok(data);
    }

    let (nowplaying, listens) = tokio::join!(
        fetch_nowplaying(&config.client, &config.api_url),
        fetch_listens(&config.client, &config.api_url, config.listens_limit),
    );
    let mut data = DashboardData {
        nowplaying: nowplaying?,
        listens: listens?,
    };

    if let Some(nowplaying) = data.nowplaying.as_mut() {
        let position = playback_position(nowplaying);
        nowplaying.position = Some(position);
    }

    *config.cache.lock().unwrap() = Some((std::time::Instant::now(), data.clone()));
    Ok(data)
}

#[cfg(feature = "ssr")]
async fn fetch_nowplaying(
    client: &reqwest::Client,
    api_url: &str,
) -> Result<Option<NowPlaying>, ServerFnError> {
    let url = format!("{api_url}/api/v1/nowplaying");
    let response = client.get(&url).send().await?;
    match response.status() {
        reqwest::StatusCode::NO_CONTENT => Ok(None),
        reqwest::StatusCode::OK => Ok(Some(response.json().await?)),
        status => Err(ServerFnError::new(format!(
            "nowplaying API returned {status}"
        ))),
    }
}

#[cfg(feature = "ssr")]
async fn fetch_listens(
    client: &reqwest::Client,
    api_url: &str,
    limit: u64,
) -> Result<Vec<Listen>, ServerFnError> {
    let url = format!("{api_url}/api/v1/listens?limit={limit}");
    let body: nowplaying_api::Listens = client.get(&url).send().await?.json().await?;
    Ok(body.listens)
}

/// wasm-bindgen output, embedded into the server binary by `build.rs`.
#[cfg(not(target_arch = "wasm32"))]
pub static HYDRATE_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/dashboard.js"));

#[cfg(not(target_arch = "wasm32"))]
pub static HYDRATE_WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dashboard_bg.wasm"));

/// Browser entry point: hydrate the server-rendered app.
#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    console_error_panic_hook::set_once();
    leptos::mount::hydrate_body(App);
}
