mod state;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use axum::extract::{Query, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use nowplaying_proto::SubmitRequest;
use serde::Deserialize;
use serde_json::json;

use crate::state::{unix_now, State};
use nowplaying_api::NowPlaying;

const POSITIONLESS_GRACE_SECS: i64 = 60;

struct AppState {
    state: Mutex<State>,
    token: String,
    clear_slack_secs: i64,
    clear_positionless: bool,
    stale_secs: i64,
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
}

#[allow(clippy::cast_precision_loss)]
fn is_expired(
    np: &NowPlaying,
    now: i64,
    slack_secs: i64,
    clear_positionless: bool,
    stale_secs: i64,
) -> bool {
    // Clients that report a position refresh it every poll, playing or paused,
    // so a silent one is dead. Positionless clients (for example plain
    // ListenBrainz scrobblers) report once per track, so they are exempt and
    // use the duration/grace policy below instead.
    if stale_secs > 0 && np.position.is_some() && now - np.updated_at > stale_secs {
        return true;
    }
    if np.paused {
        return false;
    }
    let Some(duration) = np.length.filter(|duration| *duration > 0) else {
        return false;
    };
    let deadline = duration + slack_secs;

    if let Some(position) = np.position {
        let elapsed = (now - np.updated_at).max(0) as f64;
        return position + elapsed >= deadline as f64;
    }

    clear_positionless && now - np.started_at > deadline + POSITIONLESS_GRACE_SECS
}

fn json_response<T: serde::Serialize>(status: StatusCode, body: T) -> Response {
    (status, Json(body)).into_response()
}

fn err(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": message }))
}

fn ok() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

fn unauthorized() -> Response {
    err(StatusCode::UNAUTHORIZED, "invalid authorization token")
}

fn authorized(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if state.token.is_empty() {
        return Some(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "server not configured: NOWPLAYING_TOKEN is not set",
        ));
    }
    let Some(value) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return Some(unauthorized());
    };
    let Some((scheme, key)) = value.split_once(' ') else {
        return Some(unauthorized());
    };
    if scheme.eq_ignore_ascii_case("token") && key == state.token {
        None
    } else {
        Some(unauthorized())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bind = std::env::var("NOWPLAYING_BIND").unwrap_or_else(|_| "[::]:8080".to_string());
    let token = std::env::var("NOWPLAYING_TOKEN").unwrap_or_default();
    let data = std::env::var("NOWPLAYING_DATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let clear_slack_secs = env_parse("NOWPLAYING_CLEAR_SLACK_SECS").unwrap_or(10);
    let clear_positionless = std::env::var("NOWPLAYING_CLEAR_POSITIONLESS").map_or(true, |value| {
        value != "0" && !value.eq_ignore_ascii_case("false")
    });
    let stale_secs = env_parse("NOWPLAYING_STALE_SECS").unwrap_or(300);

    let state = Arc::new(AppState {
        state: Mutex::new(match &data {
            Some(path) => State::load(path)?,
            None => State::new(),
        }),
        token,
        clear_slack_secs,
        clear_positionless,
        stale_secs,
    });

    let app = Router::new()
        .route("/", get(health))
        .route("/1/submit-listens", axum::routing::post(submit_listens))
        .route("/1/validate-token", get(validate_token))
        .route("/api/v1/nowplaying", get(nowplaying))
        .route("/api/v1/listens", get(listens))
        .with_state(state);

    let addr: SocketAddr = bind
        .parse()
        .with_context(|| format!("invalid NOWPLAYING_BIND: {bind}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot bind {addr}"))?;

    println!("nowplaying listening on {addr}");
    if let Some(path) = &data {
        println!("nowplaying history: {}", path.display());
    }
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> impl IntoResponse {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

async fn validate_token(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = authorized(&state, &headers) {
        return response;
    }
    json_response(
        StatusCode::OK,
        json!({
            "user_name": "nowplaying",
            "token_valid": true,
            "valid": true,
        }),
    )
}

fn scrobble_played_seconds(
    state: &State,
    listen: &nowplaying_proto::Listen,
    now: i64,
    stale_secs: i64,
) -> Option<i64> {
    // Prefer the client's measurement taken when the scrobble was generated:
    // delivery may be delayed by the retry queue, which would otherwise make
    // the server-side measurement depend on when the request arrived.
    if let Some(played) = listen.track_metadata.additional_info.played_seconds {
        return Some(played.max(0));
    }
    state
        .now_playing_for(&listen.origin())
        .filter(|np| np.title == listen.track_metadata.track_name)
        .filter(|np| stale_secs == 0 || now - np.updated_at <= stale_secs)
        .map(|np| (now - np.started_at).max(0))
}

#[allow(clippy::significant_drop_tightening)]
async fn submit_listens(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<SubmitRequest>>,
) -> Response {
    if let Some(response) = authorized(&state, &headers) {
        return response;
    }
    let Some(Json(request)) = body else {
        return err(StatusCode::BAD_REQUEST, "invalid JSON body");
    };

    match request.listen_type.as_str() {
        "playing_now" => {
            let Some(listen) = request.payload.first() else {
                return err(StatusCode::BAD_REQUEST, "playing_now payload is empty");
            };
            state
                .state
                .lock()
                .unwrap()
                .report_now_playing(listen, unix_now());
            ok()
        }
        "single" | "import" => {
            if request.payload.is_empty() {
                return err(StatusCode::BAD_REQUEST, "payload is empty");
            }
            let now = unix_now();
            let stale_secs = state.stale_secs;
            let mut state = state.state.lock().unwrap();
            for listen in &request.payload {
                // A retry of the same `single` submission is identified by its
                // playback start time plus the track identity; skip it instead
                // of adding a duplicate row. Imports are not deduplicated.
                if request.listen_type == "single"
                    && state.contains_listen(
                        listen.listened_at.unwrap_or(now),
                        &listen.origin(),
                        &listen.track_metadata.artist_name,
                        &listen.track_metadata.track_name,
                    )
                {
                    continue;
                }
                // How long the reporter's matching session occupied the slot.
                // Newer clients stamp this at generation time; for older
                // clients fall back to the server-side session timing.
                let played_seconds = if request.listen_type == "single" {
                    scrobble_played_seconds(&state, listen, now, stale_secs)
                } else {
                    None
                };
                state.insert_listen(listen, now, played_seconds);
            }
            ok()
        }
        other => err(
            StatusCode::BAD_REQUEST,
            &format!("unknown listen_type: {other}"),
        ),
    }
}

async fn nowplaying(AxumState(state): AxumState<Arc<AppState>>) -> Response {
    let now = unix_now();
    let slack = state.clear_slack_secs;
    let positionless = state.clear_positionless;
    let stale_secs = state.stale_secs;
    let np = {
        let mut state = state.state.lock().unwrap();
        state
            .select_now_playing(|np| is_expired(np, now, slack, positionless, stale_secs))
            .cloned()
    };
    let Some(np) = np else {
        return StatusCode::NO_CONTENT.into_response();
    };
    json_response(StatusCode::OK, np)
}

#[derive(Debug, Deserialize)]
struct LimitQuery {
    limit: Option<usize>,
}

async fn listens(
    AxumState(state): AxumState<Arc<AppState>>,
    Query(query): Query<LimitQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(30).clamp(1, 100);
    let listens = state.state.lock().unwrap().list_listens(limit);
    json_response(
        StatusCode::OK,
        nowplaying_api::Listens {
            count: listens.len(),
            listens,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLACK: i64 = 10;
    const STALE: i64 = 300;

    fn track(
        position: Option<f64>,
        started_at: i64,
        updated_at: i64,
        paused: bool,
        duration: Option<i64>,
    ) -> NowPlaying {
        NowPlaying {
            origin: "test".to_string(),
            origin_url: None,
            artist: "artist".to_string(),
            title: "title".to_string(),
            album: None,
            length: duration,
            paused,
            position,
            started_at,
            updated_at,
        }
    }

    #[test]
    fn position_expires_near_the_end() {
        let np = track(Some(210.0), 1000, 1000, false, Some(212));
        assert!(!is_expired(&np, 1000, SLACK, true, STALE));
        assert!(is_expired(&np, 1012, SLACK, true, STALE));
    }

    #[test]
    fn paused_tracks_do_not_expire_by_duration() {
        // A live paused client keeps refreshing updated_at.
        let np = track(Some(999.0), 1000, 2000, true, Some(212));
        assert!(!is_expired(&np, 2000, SLACK, true, STALE));
    }

    #[test]
    fn stale_paused_client_expires() {
        let np = track(Some(50.0), 1000, 1000, true, Some(212));
        assert!(!is_expired(&np, 1300, SLACK, true, STALE));
        assert!(is_expired(&np, 1301, SLACK, true, STALE));
    }

    #[test]
    fn stale_position_client_expires_with_unknown_duration() {
        let np = track(Some(10.0), 1000, 1000, false, None);
        assert!(!is_expired(&np, 1300, SLACK, true, STALE));
        assert!(is_expired(&np, 1301, SLACK, true, STALE));
    }

    #[test]
    fn stale_timeout_can_be_disabled() {
        let np = track(Some(10.0), 1000, 1000, false, None);
        assert!(!is_expired(&np, 99_999, SLACK, true, 0));
    }

    #[test]
    fn backward_seek_is_not_expired() {
        let np = track(Some(5.0), 1000, 1000, false, Some(212));
        assert!(!is_expired(&np, 1015, SLACK, true, STALE));
    }

    #[test]
    fn positionless_uses_grace() {
        let np = track(None, 0, 0, false, Some(212));
        assert!(!is_expired(&np, 282, SLACK, true, STALE));
        assert!(is_expired(&np, 283, SLACK, true, STALE));
        assert!(!is_expired(&np, 283, SLACK, false, STALE));
    }

    #[test]
    fn positionless_unknown_duration_does_not_expire() {
        // A plain ListenBrainz client reports once per track, so the staleness
        // timeout must not apply to it.
        let np = track(None, 1000, 1000, false, None);
        assert!(!is_expired(&np, 1000 + 24 * 3600, SLACK, true, STALE));
    }

    fn submitted_listen(
        origin: &str,
        title: &str,
        listened_at: Option<i64>,
        played_seconds: Option<i64>,
    ) -> nowplaying_proto::Listen {
        nowplaying_proto::Listen {
            listened_at,
            track_metadata: nowplaying_proto::TrackMetadata {
                artist_name: "artist".to_string(),
                track_name: title.to_string(),
                release_name: None,
                additional_info: nowplaying_proto::AdditionalInfo {
                    music_service_name: Some(origin.to_string()),
                    played_seconds,
                    ..nowplaying_proto::AdditionalInfo::default()
                },
            },
        }
    }

    #[test]
    fn client_played_seconds_wins_over_delayed_arrival() {
        let mut state = State::new();
        state.report_now_playing(&submitted_listen("player-a", "track-a", None, None), 1_000);
        let listen = submitted_listen("player-a", "track-a", Some(1_000), Some(42));
        assert_eq!(
            scrobble_played_seconds(&state, &listen, 2_000, STALE),
            Some(42)
        );
    }

    #[test]
    fn played_seconds_falls_back_to_server_timing_for_old_clients() {
        let mut state = State::new();
        state.report_now_playing(&submitted_listen("player-a", "track-a", None, None), 1_000);
        let listen = submitted_listen("player-a", "track-a", Some(1_000), None);
        assert_eq!(
            scrobble_played_seconds(&state, &listen, 1_150, STALE),
            Some(150)
        );
        assert_eq!(
            scrobble_played_seconds(&state, &listen, 1_150 + STALE + 1, STALE),
            None
        );
    }
}
