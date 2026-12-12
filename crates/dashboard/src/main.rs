use axum::{
    body::Body,
    extract::State,
    http::Request,
    response::Response,
    routing::{get, post},
    Router,
};
use leptos::prelude::*;
use nowplaying_dashboard::shell;

#[cfg(dashboard_assets)]
use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};

async fn render(State(options): State<LeptosOptions>, request: Request<Body>) -> Response {
    let handler = leptos_axum::render_app_async(move || shell(&options));
    handler(request).await
}

async fn security_headers(request: Request<Body>, next: axum::middleware::Next) -> Response {
    use axum::http::{header::HeaderName, HeaderValue};

    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    response
}

#[cfg(dashboard_assets)]
fn make_etag(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

#[cfg(dashboard_assets)]
fn asset_response(
    headers: &HeaderMap,
    content_type: &'static str,
    etag: &'static str,
    body: Body,
) -> Response {
    if headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag)
    {
        return StatusCode::NOT_MODIFIED.into_response();
    }

    (
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::ETAG, etag),
        ],
        body,
    )
        .into_response()
}

#[cfg(dashboard_assets)]
async fn hydrate_js(headers: HeaderMap) -> Response {
    static ETAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let etag = ETAG.get_or_init(|| make_etag(nowplaying_dashboard::HYDRATE_JS.as_bytes()));

    asset_response(
        &headers,
        "text/javascript; charset=utf-8",
        etag,
        Body::from(nowplaying_dashboard::HYDRATE_JS),
    )
}

#[cfg(dashboard_assets)]
async fn hydrate_wasm(headers: HeaderMap) -> Response {
    static ETAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let etag = ETAG.get_or_init(|| make_etag(nowplaying_dashboard::HYDRATE_WASM));

    asset_response(
        &headers,
        "application/wasm",
        etag,
        Body::from(nowplaying_dashboard::HYDRATE_WASM),
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    any_spawner::Executor::init_tokio()?;

    let options = LeptosOptions::builder()
        .output_name("dashboard")
        .site_pkg_dir("pkg")
        .build();
    let bind =
        std::env::var("NOWPLAYING_DASHBOARD_BIND").unwrap_or_else(|_| "0.0.0.0:3000".to_string());

    #[allow(unused_mut)]
    let mut router = Router::new()
        .route("/", get(render))
        .route("/api/{*fn_name}", post(leptos_axum::handle_server_fns));

    #[cfg(dashboard_assets)]
    {
        router = router
            .route("/pkg/dashboard.js", get(hydrate_js))
            .route("/pkg/dashboard_bg.wasm", get(hydrate_wasm));
    }

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    println!("nowplaying-dashboard listening on {bind}");
    axum::serve(
        listener,
        router
            .with_state(options)
            .layer(axum::middleware::from_fn(security_headers)),
    )
    .await?;
    Ok(())
}
