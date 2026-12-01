// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Static frontend files and the SPA entry document.

use std::io::Read;
use std::path::PathBuf;

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::Router;
use tower_http::services::ServeDir;

// ---- Web UI ----------------------------------------------------------------

/// Hashed assets under `/static/assets/immutable/` are immutable; HTML and
/// other files must revalidate.
const FRONTEND_REVALIDATE: &str = "no-cache";
const FRONTEND_IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Serve the built web UI alongside the API.
///
/// The device build is emitted with `base: "/static"` (ui/vite.config.ts),
/// so every asset it references lives under that prefix; the client-side
/// router owns every other path, which is what the fallback answers.
///
/// `dir` is resolved per request, not here: a directory that does not
/// exist (or shows up later) is never an error, it just 404s meanwhile.
pub(super) fn with_web_ui(router: Router, dir: PathBuf) -> Router {
    let index = dir.join("index.html");
    let frontend = Router::new()
        .nest_service("/static", ServeDir::new(dir).precompressed_gzip())
        .fallback(move |method: Method, uri: Uri| spa_entry(index.clone(), method, uri))
        .layer(axum::middleware::from_fn(frontend_cache_control));
    router.merge(frontend)
}

/// Serve `index.html` for unmatched GET document paths (excluding file paths
/// with `.` and `/api`).
async fn spa_entry(index: PathBuf, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if method == Method::GET && !path.contains('.') && !path.starts_with("/api") {
        if let Ok(html) = tokio::fs::read_to_string(&index).await {
            return Html(html).into_response();
        }
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// Apply the frontend policy independently of Content-Type, including on
/// conditional responses (304), which need not have a Content-Type header.
/// Errors must never inherit the year-long freshness of a hashed asset.
async fn frontend_cache_control(mut request: Request, next: Next) -> Response {
    let immutable = request
        .uri()
        .path()
        .starts_with("/static/assets/immutable/");
    let static_file =
        request.uri().path() == "/static" || request.uri().path().starts_with("/static/");
    let head = request.method() == Method::HEAD;
    let (gzip, identity) = accepted_encodings(request.headers());
    if static_file && (gzip || identity) {
        // Only a .gz file may exist on disk. Ask ServeDir for that variant,
        // then decode it for this client. Ranges refer to the identity bytes,
        // not the compressed bytes: ignore Range and return a full 200.
        request
            .headers_mut()
            .insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        if !gzip {
            request.headers_mut().remove(header::RANGE);
            request.headers_mut().remove(header::IF_RANGE);
        }
    }
    let mut response = if static_file && !gzip && !identity {
        StatusCode::NOT_ACCEPTABLE.into_response()
    } else {
        next.run(request).await
    };
    if static_file {
        let encoded = response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|value| value == "gzip");
        if response.status().is_success() {
            if (encoded && !gzip && !identity) || (!encoded && !identity) {
                response = StatusCode::NOT_ACCEPTABLE.into_response();
            } else if encoded && !gzip {
                response = decode_gzip(response, head).await;
            }
        }
        // ServeDir 0.6.8 does not emit Vary for precompressed files. Include
        // it on 304s and errors too, so representations never share a cache key.
        response
            .headers_mut()
            .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    let cache_control = if immutable
        && (response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED)
    {
        FRONTEND_IMMUTABLE
    } else {
        FRONTEND_REVALIDATE
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}

/// Gzip is preferred when acceptable; identity is the fallback. An explicit
/// coding overrides a wildcard, including gzip;q=0. Absent Accept-Encoding
/// gets identity for compatibility with simple HTTP clients.
fn accepted_encodings(headers: &HeaderMap) -> (bool, bool) {
    let mut gzip = None;
    let mut identity = None;
    let mut wildcard = None;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else { continue };
        for item in value.split(',') {
            let mut parts = item.trim().split(';');
            let coding = parts.next().unwrap_or_default().trim();
            let mut quality = 1.0_f32;
            for parameter in parts {
                if let Some((name, value)) = parameter.trim().split_once('=') {
                    if name.trim().eq_ignore_ascii_case("q") {
                        quality = value.trim().parse().unwrap_or(0.0);
                    }
                }
            }
            let acceptable = quality > 0.0 && quality <= 1.0;
            if coding.eq_ignore_ascii_case("gzip") {
                gzip = Some(acceptable);
            } else if coding.eq_ignore_ascii_case("identity") {
                identity = Some(acceptable);
            } else if coding == "*" {
                wildcard = Some(acceptable);
            }
        }
    }
    (
        gzip.or(wildcard).unwrap_or(false),
        identity.unwrap_or(wildcard != Some(false)),
    )
}

async fn decode_gzip(response: Response, head: bool) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::ACCEPT_RANGES);
    if head {
        return Response::from_parts(parts, Body::empty());
    }
    // This fallback is only for clients without gzip support. Normal browser
    // requests stream the compressed file directly through ServeDir. Decode
    // on a blocking worker so CPU work cannot stall the async runtime.
    let Ok(compressed) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let decoded = tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(&compressed[..]).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    })
    .await;
    match decoded {
        Ok(Ok(bytes)) => Response::from_parts(parts, Body::from(bytes)),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
