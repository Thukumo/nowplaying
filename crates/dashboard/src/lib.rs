//! Shared view code for the nowplaying dashboard.
//!
//! The same [`App`] component is rendered on the server (`ssr` feature) and
//! hydrated in the browser (`hydrate` feature). The dashboard data is loaded
//! through a [`Resource`], which Leptos serializes into the SSR response and
//! reuses during hydration instead of fetching it a second time.
//!
//! Views are built with the builder API rather than the `view!` macro.

use leptos::html::{a, body, dd, dl, dt, h1, h2, head, html, li, meta, p, title, ul};
use leptos::prelude::*;
use leptos::tachys::html::doctype;
use leptos::tachys::view::any_view::AnyView;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NowPlaying {
    pub origin: String,
    pub origin_url: Option<String>,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub length: Option<i64>,
    pub paused: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listen {
    pub listened_at: i64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub duration: Option<i64>,
    pub played_seconds: Option<i64>,
    pub origin: String,
    pub origin_url: Option<String>,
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

fn now_playing_view(nowplaying: Option<NowPlaying>) -> AnyView {
    let Some(NowPlaying {
        origin,
        origin_url,
        artist,
        title,
        album,
        length,
        paused,
        updated_at,
    }) = nowplaying
    else {
        return p().child("Nothing is playing.").into_any();
    };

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
    ))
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

                li().child((
                    fmt_jst(listened_at),
                    played_seconds.map(|played| ("〜", fmt_jst(listened_at + played))),
                    " | ",
                    track_label(artist, title, album, origin_url.as_deref()),
                    duration.map(|duration| (" [", duration.to_string(), "s]")),
                    " @ ",
                    origin,
                ))
            })
            .collect::<Vec<_>>(),
    )
    .into_any()
}

fn dashboard(data: DashboardData) -> AnyView {
    let DashboardData {
        nowplaying,
        listens,
    } = data;

    (
        h1().child("Now Playing"),
        now_playing_view(nowplaying),
        h2().child("Recent"),
        listens_view(listens),
    )
        .into_any()
}

/// Dashboard body; rendered on the server and hydrated in the browser.
#[allow(clippy::must_use_candidate)]
#[component]
pub fn App() -> impl IntoView {
    let data = Resource::new_blocking(|| (), |()| get_dashboard());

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
                    Some(Ok(data)) => dashboard(data),
                    Some(Err(error)) => p()
                        .child(format!("nowplaying dashboard: {error}"))
                        .into_any(),
                    None => ().into_any(),
                }
            }))
            .build(),
    )
}

/// Full document shell. `HydrationScripts` adds the loader for the WASM build
/// of [`App`], so the page hydrates from the resource data serialized here.
#[allow(clippy::must_use_candidate)]
pub fn shell(options: &LeptosOptions) -> impl IntoView {
    #[cfg(dashboard_assets)]
    let hydration = HydrationScripts(
        HydrationScriptsProps::builder()
            .options(options.clone())
            .build(),
    )
    .into_any();
    #[cfg(not(dashboard_assets))]
    let hydration = {
        let _ = options;
        ().into_any()
    };

    let head = head().child((
        meta().charset("utf-8"),
        title().child("nowplaying"),
        hydration,
    ));
    let body = body().child(App());

    (doctype("html"), html().lang("ja").child((head, body)))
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
fn cached_data(config: &ServerConfig) -> Option<DashboardData> {
    let cache = config.cache.lock().unwrap();
    cache.as_ref().and_then(|(at, data)| {
        (at.elapsed() < std::time::Duration::from_secs(1)).then(|| data.clone())
    })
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
    let data = DashboardData {
        nowplaying: nowplaying?,
        listens: listens?,
    };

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
    #[derive(Deserialize)]
    struct Listens {
        listens: Vec<Listen>,
    }

    let url = format!("{api_url}/api/v1/listens?limit={limit}");
    let body: Listens = client.get(&url).send().await?.json().await?;
    Ok(body.listens)
}

/// wasm-bindgen output, embedded into the server binary by `build.rs`.
#[cfg(dashboard_assets)]
pub static HYDRATE_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/dashboard.js"));

#[cfg(dashboard_assets)]
pub static HYDRATE_WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dashboard_bg.wasm"));

/// Browser entry point: hydrate the server-rendered app.
#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    console_error_panic_hook::set_once();
    leptos::mount::hydrate_body(App);
}
