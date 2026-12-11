// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! HTTP server (AdSpace Studio `/app/`, `adk-surface` web home `/ui/`,
//! REST API, and OAuth callback) and console REPL.
//!
//! HTTP serve mode builds on `adk-server`'s [`ServerBuilder`] and
//! `adk-surface`'s [`SurfaceEngine`] / web home, while console mode uses
//! `adk-cli`'s [`Launcher`] readline REPL. The redirect handler writes the
//! exchanged Google tokens into the chat session named by the signed `state`
//! parameter, so credentials are attached to sessions, never to the server —
//! and then resumes that chat with a turn of its own, so the user does not
//! have to come back and say "done" (the web UI polls the session and shows
//! the continuation).

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use adk_cli::Launcher;
use adk_rust::artifact::{ArtifactService, LoadRequest, SaveRequest};
use adk_rust::runner::Runner;
use adk_rust::server::{
    RequestContext, RequestContextError, RequestContextExtractor, SecurityConfig, ServerBuilder,
    ServerConfig, shutdown_signal,
};
use adk_rust::session::SessionService;
use adk_rust::{ApprovalService, CacheCapable, GovernanceControl, RunConfig, SingleAgentLoader};
use adk_surface::genui::GenuiWiring;
use adk_surface::{GrantedUse, LocalSource, Place, SurfaceEngine};
use async_trait::async_trait;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{AppendHeaders, Html, IntoResponse, Redirect, Response};
use axum::routing::{get, get_service, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures::stream::StreamExt as _;

use crate::agent::{AgentRuntime, TurnRunner};
use crate::auth::oauth::OAUTH_CALLBACK_PATH;
use crate::auth::{
    AuthenticatedUser, CREDENTIALS_STATE_KEY, LOGIN_SENTINEL_APP, OAuthToken,
    SessionCredentialManager, SessionRef, USER_CREDENTIALS_STATE_KEY,
};
use crate::config::{APP_NAME, PRESET_IMAGE_MODELS, PRESET_MODELS, PRESET_VIDEO_MODELS};

/// Query parameters Google sends to the OAuth redirect URI.
#[derive(Debug, serde::Deserialize)]
pub struct OAuthCallbackQuery {
    /// Authorization code.
    pub code: Option<String>,
    /// Signed state we generated when starting the flow.
    pub state: Option<String>,
    /// Error code when the user denied access.
    pub error: Option<String>,
}

/// Who may change the server-wide LLM / image / video models through
/// `POST /auth/models` (`ADMIN_EMAILS`, comma-separated, case-insensitive).
///
/// The models are process-global — switching them affects every user — so
/// when Google Sign-In is configured only listed administrators may do it.
/// Without Sign-In (local development, single anonymous user) an empty list
/// means "anyone", because there is no identity to check.
#[derive(Clone, Debug, Default)]
pub struct AdminAllowList(Arc<Vec<String>>);

impl AdminAllowList {
    /// Reads `ADMIN_EMAILS` from the environment.
    pub fn from_env() -> Self {
        Self::new(
            std::env::var("ADMIN_EMAILS")
                .unwrap_or_default()
                .split(',')
                .map(str::to_string),
        )
    }

    /// Builds the list from email addresses (blank entries are ignored).
    pub fn new(emails: impl IntoIterator<Item = String>) -> Self {
        Self(Arc::new(
            emails
                .into_iter()
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect(),
        ))
    }

    /// Whether no administrator is configured.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `email` is an administrator.
    pub fn allows(&self, email: &str) -> bool {
        let email = email.trim().to_ascii_lowercase();
        self.0.contains(&email)
    }
}

/// Shared state of the OAuth routes.
#[derive(Clone)]
pub struct OAuthRoutes {
    /// OAuth client + state signing.
    pub credentials: Arc<SessionCredentialManager>,
    /// Where the exchanged tokens are written.
    pub sessions: Arc<dyn SessionService>,
    /// When set, the chat is resumed automatically after a successful
    /// authorization (see [`resume_message`]).
    pub resume: Option<Arc<TurnRunner>>,
    /// Users allowed to switch the server-wide models.
    pub admins: AdminAllowList,
}

/// The user-role message that resumes a chat after Google access was granted.
pub fn resume_message(token: &OAuthToken) -> String {
    let granted: Vec<&str> = token
        .scopes
        .iter()
        .map(|s| s.rsplit('/').next().unwrap_or(s))
        .collect();
    if granted.is_empty() {
        "Google access has been granted for this chat. Continue with the request that needed it."
            .to_string()
    } else {
        format!(
            "Google access has been granted for this chat ({}). Continue with the request that needed it.",
            granted.join(", ")
        )
    }
}

/// Resumes `session` in the background after an authorization.
fn spawn_resume(runner: Arc<TurnRunner>, session: SessionRef, token: &OAuthToken) {
    let message = resume_message(token);
    tokio::spawn(async move {
        match runner.run_text(&session, &message).await {
            Ok(events) => tracing::info!(
                "Resumed session {session} after Google authorization ({events} events)"
            ),
            Err(e) => {
                tracing::warn!("Could not resume session {session} after authorization: {e:#}")
            }
        }
    });
}

/// Path of the SSE stream delivering real-time `auth_required` events.
pub const AUTH_EVENTS_PATH: &str = "/oauth2/events";
/// Path where consent status acknowledgments are reported.
pub const AUTH_ACK_PATH: &str = "/oauth2/ack";
/// Cookie name storing the signed Google user profile for `/app/`.
pub const USER_COOKIE_NAME: &str = "adspace_user";
/// Cookie binding a Google Sign-In started by `/auth/login` to the browser
/// that started it; only sent back to the callback path.
pub const LOGIN_NONCE_COOKIE_NAME: &str = "adspace_login";
/// Lifetime of the `adspace_user` cookie (matches `verify_user_cookie`).
const USER_COOKIE_MAX_AGE_SECS: u64 = 7 * 86_400;
/// Lifetime of the sign-in nonce cookie (matches the OAuth state TTL).
const LOGIN_NONCE_MAX_AGE_SECS: u64 = 15 * 60;
/// Largest JSON API response that is buffered to strip credentials from it;
/// bigger ones are refused (never served unscrubbed).
const MAX_SCRUBBED_JSON_BYTES: usize = 64 * 1024 * 1024;
/// Largest single SSE event that is buffered to strip credentials from it.
const MAX_SCRUBBED_SSE_EVENT_BYTES: usize = 32 * 1024 * 1024;
/// Default time in-flight requests get to finish after SIGTERM
/// (`SHUTDOWN_GRACE_SECS`; Cloud Run allows 10 s).
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(8);
/// Custom AdSpace Agent studio interface HTML (`/app/`).
const STUDIO_HTML: &str = include_str!("studio.html");
/// Custom AdSpace Agent studio interface CSS (`/app/app.css`).
const STUDIO_CSS: &str = include_str!("studio.css");
/// Stylesheet of the `adk-ui` renderer (`/app/adk-ui.css`).
const ADK_UI_CSS: &str = include_str!("adk-ui.css");
/// Marketing showcase landing page HTML (`/` and `/index.html`).
const MARKETING_INDEX_HTML: &str = include_str!("../assets/index.html");
/// Interactive 12-slide HTML pitch deck (`/pitch-deck.html`).
const MARKETING_PITCH_DECK_HTML: &str = include_str!("../assets/pitch-deck.html");
/// Shared showcase design system stylesheet (`/showcase.css`).
const MARKETING_SHOWCASE_CSS: &str = include_str!("../assets/showcase.css");
/// Marketing page stylesheet (`/marketing.css`).
const MARKETING_CSS: &str = include_str!("../assets/marketing.css");
/// Marketing page interactivity script (`/marketing.js`).
const MARKETING_JS: &str = include_str!("../assets/marketing.js");
/// Pitch deck stylesheet (`/deck.css`).
const MARKETING_DECK_CSS: &str = include_str!("../assets/deck.css");
/// Pitch deck controller script (`/deck.js`).
const MARKETING_DECK_JS: &str = include_str!("../assets/deck.js");

/// Expands a list of module paths into the `match` arms of [`app_module`] so
/// the served file list lives in exactly one place.
macro_rules! app_modules {
    ($($path:literal),* $(,)?) => {
        /// Resolves a path relative to `/app/` to the embedded ES module
        /// source, or `None` for anything that is not a module we ship.
        fn app_module(name: &str) -> Option<&'static str> {
            match name {
                $($path => Some(include_str!(concat!("app/", $path))),)*
                _ => None,
            }
        }
    };
}

// Custom AdSpace Agent studio client, served as native ES modules under
// `/app/<path>` (`/app/app.js` is the entry point loaded by `studio.html`).
app_modules! {
    "app.js",
    "approvals.js",
    "adk-ui/a2ui.js",
    "adk-ui/charts.js",
    "adk-ui/components.js",
    "adk-ui/index.js",
    "adk-ui/modal.js",
    "adk-ui/tables.js",
    "auth.js",
    "dom.js",
    "format.js",
    "markdown.js",
    "oauth-popup.js",
    "prefs.js",
    "sessions.js",
    "settings-ui.js",
    "sse.js",
    "stage-bridge.js",
    "stage.js",
    "state.js",
    "status.js",
    "transcript.js",
    "usage/counter.js",
    "usage/pricing.js",
    "usage/session-usage.js",
    "usage/telemetry.js",
}

/// Inline AdSpace layered-diamond SVG favicon served at `/favicon.svg` and `/favicon.ico`.
const STUDIO_FAVICON_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 36 36\">\
<path d=\"M18 17L32 24.5L18 32L4 24.5L18 17Z\" fill=\"#00BC2C\"/>\
<path d=\"M18 10L32 17.5L18 25L4 17.5L18 10Z\" fill=\"#0070D4\" fill-opacity=\"0.88\"/>\
<path d=\"M18 3L32 10.5L18 18L4 10.5L18 3Z\" fill=\"#BCD8EC\" fill-opacity=\"0.86\"/>\
</svg>";

/// Body of `POST /oauth2/ack`.
#[derive(Debug, serde::Deserialize)]
pub struct OAuthAckRequest {
    /// Opaque `request_id` from the `auth_required` event.
    pub request_id: String,
    /// Whether `window.open` succeeded in the browser tab.
    pub opened: bool,
}

/// Script run by the callback page: tells the chat tab how the authorization
/// went — over a same-origin `BroadcastChannel`, because Google's sign-in
/// pages set COOP `same-origin` and sever `window.opener` (kept as a second
/// path) — and, on success, closes the popup immediately.
fn callback_script(status: &str) -> String {
    format!(
        "(function(){{var m={{type:\"adspace:oauth\",status:\"{status}\"}};\
         try{{if(\"BroadcastChannel\" in window){{new BroadcastChannel(\"adspace:oauth\").postMessage(m);}}}}catch(e){{}}\
         try{{if(window.opener&&!window.opener.closed){{window.opener.postMessage(m,location.origin);}}}}catch(e){{}}\
         {}}})();",
        if status == "ok" || status == "login_ok" {
            "try{window.close();}catch(e){}setTimeout(function(){try{window.close();}catch(e){}if(!window.closed){location.replace(\"/app/\");}},180);"
        } else {
            ""
        }
    )
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn html_page(title: &str, body: &str, status: &str) -> Html<String> {
    let safe_title = escape_html(title);
    Html(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{safe_title}</title>\
         <link rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">\
         <style>body{{font-family:\"Google Sans Flex\",\"Google Sans\",-apple-system,BlinkMacSystemFont,sans-serif;background:radial-gradient(640px 420px at 14% 12%,rgba(124,216,144,0.22),transparent 72%),radial-gradient(560px 380px at 88% 18%,rgba(188,216,236,0.28),transparent 70%),#ffffff;color:#0a0f0c;margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;box-sizing:border-box}}\
         .card{{background:rgba(255,255,255,0.92);backdrop-filter:blur(14px);-webkit-backdrop-filter:blur(14px);border:1px solid rgba(10,15,12,0.1);border-radius:28px;padding:32px 36px;max-width:440px;width:100%;box-shadow:0 16px 40px -12px rgba(10,24,16,0.12),0 2px 8px -2px rgba(10,24,16,0.05)}}\
         h1{{font-size:22px;font-weight:550;letter-spacing:-0.018em;margin:0 0 10px}}p{{font-size:15px;line-height:1.55;color:#2b3a32;margin:0}}\
         code{{background:#f2f9f4;border:1px solid rgba(10,15,12,0.09);padding:2px 6px;border-radius:6px;font-size:13px}}</style></head>\
         <body><div class=\"card\"><h1>{safe_title}</h1>{body}</div><script>{}</script></body></html>",
        callback_script(status)
    ))
}

fn static_bytes_response(
    req_headers: &HeaderMap,
    content_type: &'static str,
    body: &'static [u8],
) -> Response {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(body);
    // Weak validator: the compression layer may vary the exact bytes on the
    // wire, but the embedded asset content is what the tag identifies.
    let mut opaque = String::with_capacity(18);
    opaque.push('"');
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut opaque, "{b:02x}");
    }
    opaque.push('"');
    let etag = format!("W/{opaque}");

    // Weak comparison (RFC 9110 §8.8.3.2): ignore `W/` on both sides.
    let matches_etag = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',').any(|candidate| {
                let candidate = candidate.trim();
                let stripped = candidate.strip_prefix("W/").unwrap_or(candidate);
                stripped == "*" || stripped == opaque
            })
        });

    let etag_val = HeaderValue::from_str(&etag).expect("ascii hex etag");
    if matches_etag {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                (header::ETAG, etag_val),
            ],
        )
            .into_response();
    }

    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (header::ETAG, etag_val),
        ],
        body,
    )
        .into_response()
}

fn static_asset_response(
    req_headers: &HeaderMap,
    content_type: &'static str,
    body: &'static str,
) -> Response {
    static_bytes_response(req_headers, content_type, body.as_bytes())
}

/// Streams real-time `auth_required` / `auth_completed` events to `/ui/` so a
/// popup opens the instant an in-flight tool call needs Google OAuth consent.
///
/// The stream is bound to the signed-in user: it requires the `adspace_user`
/// cookie (or, without Google Sign-In, serves the anonymous default user) and
/// only delivers events for that user's sessions.
async fn oauth_events(State(routes): State<OAuthRoutes>, headers: HeaderMap) -> Response {
    let Some(user_id) = request_user_id(&headers, &routes.credentials) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let rx = routes.credentials.subscribe_events();
    let shutdown = routes.credentials.subscribe_shutdown();
    let stream = futures::stream::unfold(
        (rx, shutdown, user_id),
        |(mut rx, mut shutdown, user_id)| async move {
            if *shutdown.borrow() {
                return None;
            }
            loop {
                let next = tokio::select! {
                    _ = shutdown.changed() => None,
                    res = rx.recv() => Some(res),
                };
                match next? {
                    Ok(event) if event.user_id() == user_id => {
                        if let Ok(json) = serde_json::to_string(&event) {
                            return Some((
                                Ok::<_, Infallible>(SseEvent::default().data(json)),
                                (rx, shutdown, user_id),
                            ));
                        }
                    }
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    )
    .fuse();
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Records whether `/ui/` succeeded in opening the OAuth popup via `window.open`.
async fn oauth_ack(
    State(routes): State<OAuthRoutes>,
    headers: HeaderMap,
    Json(req): Json<OAuthAckRequest>,
) -> Response {
    let Some(user_id) = request_user_id(&headers, &routes.credentials) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let fallback_opened = routes
        .credentials
        .ack_popup(&req.request_id, &user_id, req.opened);
    Json(serde_json::json!({ "fallback_opened": fallback_opened })).into_response()
}

/// Middleware that serves the embedded AdSpace marketing showcase page at
/// `GET /` and `HEAD /` (which links to `/app/` and `/pitch-deck.html`) so the
/// `adk-surface` web home stays mounted solely under `/ui/`.
pub async fn serve_marketing_root(req: Request, next: Next) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD) && req.uri().path() == "/" {
        let is_head = *req.method() == Method::HEAD;
        let mut resp = static_asset_response(
            req.headers(),
            "text/html; charset=utf-8",
            MARKETING_INDEX_HTML,
        );
        if is_head {
            *resp.body_mut() = Body::empty();
        }
        return resp;
    }
    next.run(req).await
}

/// Serves the marketing showcase HTML (`/index.html`).
async fn marketing_index(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/html; charset=utf-8", MARKETING_INDEX_HTML)
}

/// Serves the interactive pitch deck HTML (`/pitch-deck.html`).
async fn marketing_pitch_deck(headers: HeaderMap) -> Response {
    static_asset_response(
        &headers,
        "text/html; charset=utf-8",
        MARKETING_PITCH_DECK_HTML,
    )
}

/// Serves the shared showcase stylesheet (`/showcase.css`).
async fn marketing_showcase_css(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/css; charset=utf-8", MARKETING_SHOWCASE_CSS)
}

/// Serves the marketing page stylesheet (`/marketing.css`).
async fn marketing_css(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/css; charset=utf-8", MARKETING_CSS)
}

/// Serves the marketing page script (`/marketing.js`).
async fn marketing_js(headers: HeaderMap) -> Response {
    static_asset_response(
        &headers,
        "application/javascript; charset=utf-8",
        MARKETING_JS,
    )
}

/// Serves the pitch deck stylesheet (`/deck.css`).
async fn marketing_deck_css(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/css; charset=utf-8", MARKETING_DECK_CSS)
}

/// Serves the pitch deck script (`/deck.js`).
async fn marketing_deck_js(headers: HeaderMap) -> Response {
    static_asset_response(
        &headers,
        "application/javascript; charset=utf-8",
        MARKETING_DECK_JS,
    )
}

/// Serves the custom AdSpace Agent studio HTML (`/app` and `/app/`).
async fn studio_index(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/html; charset=utf-8", STUDIO_HTML)
}

/// Serves the custom AdSpace Agent studio stylesheet (`/app/app.css`).
async fn studio_css(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/css; charset=utf-8", STUDIO_CSS)
}

/// Serves the shared `adk-ui` renderer stylesheet (`/app/adk-ui.css`).
async fn adk_ui_css(headers: HeaderMap) -> Response {
    static_asset_response(&headers, "text/css; charset=utf-8", ADK_UI_CSS)
}

/// Serves one of the studio's ES modules (`/app/{*path}`), e.g. `/app/app.js`
/// or `/app/stage.js`. Paths outside the embedded module list are 404.
async fn app_js(Path(path): Path<String>, headers: HeaderMap) -> Response {
    match app_module(&path) {
        Some(src) => static_asset_response(&headers, "application/javascript; charset=utf-8", src),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Path of the liveness check: [`healthcheck`].
pub const HEALTHCHECK_PATH: &str = "/healthcheck";

/// Answers `200 ok` when the server is responding, and looks at nothing
/// else. It is the target for a liveness probe, which restarts the instance
/// when it fails.
///
/// adk-server's `/api/health` is the wrong target for that: it asks each
/// backing service whether it is reachable (for a GCS artifact store, a
/// request to Cloud Storage on every check), so a slow or unreachable
/// dependency, or a missing permission on it, would have healthy instances
/// restarted.
async fn healthcheck() -> &'static str {
    "ok"
}

/// Serves the AdSpace SVG favicon (`/favicon.svg` and `/favicon.ico`).
async fn studio_favicon() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("image/svg+xml; charset=utf-8"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        STUDIO_FAVICON_SVG,
    )
        .into_response()
}

/// Starts a Google Sign-In flow (`openid email profile`) and redirects to Google.
///
/// The nonce embedded in the signed `state` is also set as a short-lived
/// cookie so only this browser can complete the sign-in on the callback.
async fn auth_login(State(routes): State<OAuthRoutes>) -> Response {
    match routes.credentials.begin_user_login() {
        Ok(login) => {
            let cookie = login_nonce_cookie(&routes.credentials, &login.nonce);
            ([(header::SET_COOKIE, cookie)], Redirect::to(&login.url)).into_response()
        }
        Err(e) => {
            let safe_err = escape_html(&e.to_string());
            html_page(
                "Sign-In Unavailable",
                &format!("<p>{safe_err}</p><p><a href=\"/app/\">Return to AdSpace Agent</a></p>"),
                "error",
            )
            .into_response()
        }
    }
}

/// `; Secure` when the public URL is HTTPS (cookies then never travel in clear).
fn cookie_secure_attr(credentials: &SessionCredentialManager) -> &'static str {
    if credentials.flow().config().is_https() {
        "; Secure"
    } else {
        ""
    }
}

/// `Set-Cookie` value for the signed user cookie (`max_age` 0 clears it).
fn user_cookie(credentials: &SessionCredentialManager, value: &str, max_age: u64) -> HeaderValue {
    let secure = cookie_secure_attr(credentials);
    HeaderValue::from_str(&format!(
        "{USER_COOKIE_NAME}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("valid cookie header")
}

/// `Set-Cookie` value for the sign-in nonce (`nonce` empty clears it).
fn login_nonce_cookie(credentials: &SessionCredentialManager, nonce: &str) -> HeaderValue {
    let secure = cookie_secure_attr(credentials);
    let max_age = if nonce.is_empty() {
        0
    } else {
        LOGIN_NONCE_MAX_AGE_SECS
    };
    HeaderValue::from_str(&format!(
        "{LOGIN_NONCE_COOKIE_NAME}={nonce}; Path={OAUTH_CALLBACK_PATH}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("valid cookie header")
}

fn percent_decode_segment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The user id named in the path of a user-scoped adk-server route
/// (`/api/apps/{app}/users/{user}/…`, `/api/sessions/{app}/{user}/…`,
/// `/api/run/{app}/{user}/{session}`, `/api/debug/graph/{app}/{user}/…`).
fn extract_api_path_user_id(path: &str) -> Option<String> {
    let raw_user = if let Some(rest) = path.strip_prefix("/api/apps/") {
        let mut segments = rest.split('/');
        let _app = segments.next()?;
        if segments.next()? != "users" {
            return None;
        }
        segments.next()?
    } else {
        let rest = path
            .strip_prefix("/api/sessions/")
            .or_else(|| path.strip_prefix("/api/run/"))
            .or_else(|| path.strip_prefix("/api/debug/graph/"))?;
        let mut segments = rest.split('/');
        let _app = segments.next()?;
        segments.next()?
    };
    if raw_user.is_empty() {
        return None;
    }
    Some(percent_decode_segment(raw_user))
}

/// Whether an `/api/…` response can carry session events / state (and hence
/// the OAuth token stored under [`USER_CREDENTIALS_STATE_KEY`] /
/// [`CREDENTIALS_STATE_KEY`]).
fn carries_session_state(path: &str) -> bool {
    if path.contains("/artifacts") || path.contains("/evidence/") {
        return false;
    }
    (path.starts_with("/api/apps/") && path.contains("/sessions"))
        || path.starts_with("/api/sessions")
        || path == "/api/run"
        || path == "/api/run_sse"
        || path.starts_with("/api/run/")
        || path.starts_with("/api/debug/")
        || path == "/api/surface"
        || path.starts_with("/api/surface/")
        || path == "/api/approvals"
        || path.starts_with("/api/approvals/")
        || path == "/api/reasoning_engine"
        || path == "/api/stream_reasoning_engine"
}

/// State keys whose values are OAuth tokens and must never reach a browser.
const CREDENTIAL_KEYS: [&str; 2] = [USER_CREDENTIALS_STATE_KEY, CREDENTIALS_STATE_KEY];

fn scrub_credentials_from_json(val: &mut serde_json::Value) {
    let extra_keys = crate::auth::gemini_enterprise_auth_keys();
    scrub_credentials_from_json_with(val, &extra_keys);
}

fn scrub_credentials_from_json_with(val: &mut serde_json::Value, extra_keys: &[String]) {
    match val {
        serde_json::Value::Object(map) => {
            for key in CREDENTIAL_KEYS {
                map.remove(key);
            }
            for key in extra_keys {
                map.remove(key);
            }
            map.retain(|k, _| !k.starts_with("temp:") && !k.contains("/authorizations/"));
            for v in map.values_mut() {
                scrub_credentials_from_json_with(v, extra_keys);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                scrub_credentials_from_json_with(item, extra_keys);
            }
        }
        _ => {}
    }
}

/// Fast SIMD pre-check before JSON credential scrubbing: returns `false` when
/// `bytes` contains neither `CREDENTIALS_CACHE_KEY` (a substring of every key
/// in [`CREDENTIAL_KEYS`]), any configured Gemini Enterprise auth key, nor a
/// JSON `\u` escape sequence that could spell it.
#[inline]
fn bytes_may_contain_credentials(bytes: &[u8]) -> bool {
    memchr::memmem::find(bytes, CREDENTIALS_STATE_KEY.as_bytes()).is_some()
        || memchr::memmem::find(bytes, b"temp:").is_some()
        || memchr::memmem::find(bytes, b"/authorizations/").is_some()
        || memchr::memmem::find(bytes, b"\\u").is_some()
        || memchr::memmem::find(bytes, b"\\U").is_some()
        || crate::auth::gemini_enterprise_auth_keys()
            .iter()
            .any(|k| memchr::memmem::find(bytes, k.as_bytes()).is_some())
}

/// Removes [`CREDENTIALS_STATE_KEY`] from the `data:` payload of one complete
/// SSE event (text up to and including its terminating blank line).
///
/// Non-`data:` lines (`event:`, `id:`, `retry:`, comments) are kept; the data
/// lines are joined as the SSE spec prescribes, parsed as JSON, scrubbed and
/// re-emitted as a single `data:` line. Data that is not JSON passes through.
fn scrub_sse_event(frame: &[u8]) -> Vec<u8> {
    if !bytes_may_contain_credentials(frame)
        && frame.ends_with(b"\n\n")
        && !frame.ends_with(b"\n\n\n")
        && memchr::memmem::find(frame, b"\r").is_none()
    {
        return frame.to_vec();
    }
    let text = String::from_utf8_lossy(frame);
    let body = text.trim_end_matches('\n');
    let mut out = String::with_capacity(text.len());
    let mut data_lines: Vec<&str> = Vec::new();
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match line.strip_prefix("data:") {
            Some(data) => data_lines.push(data.strip_prefix(' ').unwrap_or(data)),
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if !data_lines.is_empty() {
        let data = data_lines.join("\n");
        match serde_json::from_str::<serde_json::Value>(&data) {
            Ok(mut json) => {
                scrub_credentials_from_json(&mut json);
                out.push_str("data: ");
                out.push_str(&serde_json::to_string(&json).unwrap_or_default());
                out.push('\n');
            }
            Err(_) => {
                for line in data_lines {
                    out.push_str("data: ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out.push('\n');
    out.into_bytes()
}

/// Incremental SSE scrubber: buffers bytes until an event is complete
/// (terminated by a blank line), scrubs it and emits it.
#[derive(Default)]
struct SseScrubber {
    buf: Vec<u8>,
}

impl SseScrubber {
    /// Feeds a chunk; returns the scrubbed bytes of every event completed by it.
    fn push(&mut self, chunk: &[u8]) -> Result<Bytes, axum::Error> {
        // Bytes already buffered were scanned before, except the last one,
        // which may pair with the first byte of this chunk into `\n\n`.
        let mut search_from = self.buf.len().saturating_sub(1);
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(at) = memchr::memmem::find(&self.buf[search_from..], b"\n\n") {
            let end = search_from + at + 2;
            out.extend(scrub_sse_event(&self.buf[..end]));
            self.buf.drain(..end);
            search_from = 0;
        }
        if self.buf.len() > MAX_SCRUBBED_SSE_EVENT_BYTES {
            self.buf.clear();
            return Err(axum::Error::new(
                "SSE event too large to scrub credentials from; stream aborted",
            ));
        }
        Ok(Bytes::from(out))
    }

    /// Flushes a trailing event that was not terminated by a blank line.
    fn finish(&mut self) -> Bytes {
        if self.buf.is_empty() {
            Bytes::new()
        } else {
            Bytes::from(scrub_sse_event(&std::mem::take(&mut self.buf)))
        }
    }
}

/// Re-streams a `text/event-stream` response with credentials removed from
/// every event (`/api/run_sse`, `/api/run/{app}/{user}/{session}`).
fn scrub_sse_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let upstream = body.into_data_stream();
    let scrubbed = futures::stream::unfold(
        (upstream, SseScrubber::default(), false),
        |(mut upstream, mut scrubber, done)| async move {
            if done {
                return None;
            }
            match upstream.next().await {
                Some(Ok(chunk)) => {
                    let out = scrubber.push(&chunk);
                    let failed = out.is_err();
                    Some((out, (upstream, scrubber, failed)))
                }
                Some(Err(e)) => Some((Err(e), (upstream, scrubber, true))),
                None => {
                    let tail = scrubber.finish();
                    if tail.is_empty() {
                        None
                    } else {
                        Some((Ok(tail), (upstream, scrubber, true)))
                    }
                }
            }
        },
    )
    .fuse();
    Response::from_parts(parts, Body::from_stream(scrubbed))
}

/// Scrubs credentials from one newline-delimited JSON line (`/api/stream_reasoning_engine`).
fn scrub_ndjson_line(line: &[u8]) -> Vec<u8> {
    if !bytes_may_contain_credentials(line) {
        return line.to_vec();
    }
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    if let Ok(mut json_val) = serde_json::from_slice::<serde_json::Value>(trimmed) {
        scrub_credentials_from_json(&mut json_val);
        if let Ok(mut cleaned) = serde_json::to_vec(&json_val) {
            cleaned.push(b'\n');
            return cleaned;
        }
    }
    line.to_vec()
}

/// Incremental NDJSON scrubber for `/api/stream_reasoning_engine`.
#[derive(Default)]
struct NdjsonScrubber {
    buf: Vec<u8>,
}

impl NdjsonScrubber {
    fn push(&mut self, chunk: &[u8]) -> Result<Bytes, axum::Error> {
        let mut search_from = self.buf.len();
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(at) = memchr::memchr(b'\n', &self.buf[search_from..]) {
            let end = search_from + at + 1;
            out.extend(scrub_ndjson_line(&self.buf[..end]));
            self.buf.drain(..end);
            search_from = 0;
        }
        if self.buf.len() > MAX_SCRUBBED_SSE_EVENT_BYTES {
            self.buf.clear();
            return Err(axum::Error::new(
                "NDJSON event line too large to scrub credentials from; stream aborted",
            ));
        }
        Ok(Bytes::from(out))
    }

    fn finish(&mut self) -> Bytes {
        if self.buf.is_empty() {
            Bytes::new()
        } else {
            Bytes::from(scrub_ndjson_line(&std::mem::take(&mut self.buf)))
        }
    }
}

/// Re-streams an NDJSON response (`/api/stream_reasoning_engine`) with
/// credentials removed from every line without buffering the whole stream.
fn scrub_ndjson_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let upstream = body.into_data_stream();
    let scrubbed = futures::stream::unfold(
        (upstream, NdjsonScrubber::default(), false),
        |(mut upstream, mut scrubber, done)| async move {
            if done {
                return None;
            }
            match upstream.next().await {
                Some(Ok(chunk)) => {
                    let out = scrubber.push(&chunk);
                    let failed = out.is_err();
                    Some((out, (upstream, scrubber, failed)))
                }
                Some(Err(e)) => Some((Err(e), (upstream, scrubber, true))),
                None => {
                    let tail = scrubber.finish();
                    if tail.is_empty() {
                        None
                    } else {
                        Some((Ok(tail), (upstream, scrubber, true)))
                    }
                }
            }
        },
    )
    .fuse();
    Response::from_parts(parts, Body::from_stream(scrubbed))
}

/// Buffers an `application/json` response and removes credentials from it.
/// Bodies above [`MAX_SCRUBBED_JSON_BYTES`] are refused with `413` rather
/// than served unscrubbed.
async fn scrub_json_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_SCRUBBED_JSON_BYTES).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": format!(
                    "The session is too large to serve safely (over {} MB of JSON); start a new session or delete this one.",
                    MAX_SCRUBBED_JSON_BYTES / (1024 * 1024)
                )
            })),
        )
            .into_response();
    };
    if !bytes_may_contain_credentials(&bytes) {
        return Response::from_parts(parts, Body::from(bytes));
    }
    if let Ok(mut json_val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        scrub_credentials_from_json(&mut json_val);
        if let Ok(cleaned) = serde_json::to_vec(&json_val) {
            parts.headers.remove(header::CONTENT_LENGTH);
            return Response::from_parts(parts, Body::from(cleaned));
        }
    }
    Response::from_parts(parts, Body::from(bytes))
}

/// Middleware in front of the adk-server and `adk-surface` routes:
///
/// 1. restricts `/ui/` (the `adk-surface` web home) and `/api/surface/*` to
///    administrators (`ADMIN_EMAILS`) once Google Sign-In is configured (`/app/`
///    is the primary interface for non-admin users);
/// 2. requires the identity named in a user-scoped `/api/…` path to match the
///    caller (defence in depth — [`CookieIdentityExtractor`] makes adk-server
///    enforce the same thing on every route, including body-addressed ones);
/// 3. strips raw OAuth token secrets ([`CREDENTIALS_STATE_KEY`]) from JSON and
///    SSE responses that carry session events or state.
pub async fn guard_adk_routes(
    State((credentials, admins)): State<(Arc<SessionCredentialManager>, AdminAllowList)>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let oauth_configured = credentials.flow().config().is_configured();
    if oauth_configured && (path == "/ui" || path.starts_with("/ui/")) {
        // Once Sign-In is configured, `/ui/` is reserved for administrators
        // (`ADMIN_EMAILS`, the same list that may switch the server models);
        // everyone else is sent to `/app/`.
        let is_admin = extract_cookie_user(req.headers(), &credentials)
            .is_some_and(|user| admins.allows(&user.email));
        if !is_admin {
            return if path == "/ui" || path == "/ui/" {
                Redirect::to("/app/").into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            };
        }
    }
    if oauth_configured && (path == "/api/surface" || path.starts_with("/api/surface/")) {
        let Some(user) = extract_cookie_user(req.headers(), &credentials) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if !admins.allows(&user.email) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    if let Some(target_user_id) = extract_api_path_user_id(&path) {
        match request_user_id(req.headers(), &credentials) {
            Some(caller) if caller == target_user_id => {}
            Some(_) => return StatusCode::FORBIDDEN.into_response(),
            None => return StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    let scrub = carries_session_state(&path);
    let response = next.run(req).await;
    if !scrub || !response.status().is_success() {
        return response;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if path == "/api/stream_reasoning_engine" && content_type.starts_with("application/json") {
        scrub_ndjson_response(response)
    } else if content_type.starts_with("application/json") {
        scrub_json_response(response).await
    } else if content_type.starts_with("text/event-stream") {
        scrub_sse_response(response)
    } else {
        response
    }
}

/// Value of the cookie `name`, if present.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_hdr = headers.get(header::COOKIE)?.to_str().ok()?;
    cookie_hdr.split(';').find_map(|part| {
        part.trim()
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::to_string)
    })
}

fn extract_cookie_user(
    headers: &HeaderMap,
    credentials: &SessionCredentialManager,
) -> Option<AuthenticatedUser> {
    let cookie_hdr = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie_hdr.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix(&format!("{USER_COOKIE_NAME}="))
            && let Some(user) = credentials.verify_user_cookie(val)
        {
            return Some(user);
        }
    }
    None
}

/// The user a request acts as: the signed-in Google user, or — only while
/// Google Sign-In is not configured — the anonymous [`DEFAULT_USER_ID`].
fn request_user_id(headers: &HeaderMap, credentials: &SessionCredentialManager) -> Option<String> {
    if let Some(user) = extract_cookie_user(headers, credentials) {
        return Some(user.id);
    }
    (!credentials.flow().config().is_configured()).then(|| DEFAULT_USER_ID.to_string())
}

/// adk-server [`RequestContextExtractor`] backed by the signed `adspace_user`
/// cookie.
///
/// With it installed, adk-server's own auth layer resolves the caller on
/// *every* session / runtime / artifact / debug route — including the ones
/// that take the user id from the JSON body (`POST /api/run`, `/api/run_sse`,
/// `/api/sessions`) — rejects anonymous calls with `401` when Sign-In is
/// configured, and answers `403` when a path names another user.
pub struct CookieIdentityExtractor {
    credentials: Arc<SessionCredentialManager>,
    admins: AdminAllowList,
}

impl CookieIdentityExtractor {
    /// Creates the extractor for `credentials`.
    pub fn new(credentials: Arc<SessionCredentialManager>) -> Self {
        Self {
            credentials,
            admins: AdminAllowList::default(),
        }
    }

    /// Configures the administrator allow-list used to grant the `"operator"`
    /// scope (required for `adk-surface` Stop/Resume All).
    pub fn with_admins(mut self, admins: AdminAllowList) -> Self {
        self.admins = admins;
        self
    }
}

#[async_trait]
impl RequestContextExtractor for CookieIdentityExtractor {
    async fn extract(&self, parts: &Parts) -> Result<RequestContext, RequestContextError> {
        match extract_cookie_user(&parts.headers, &self.credentials) {
            Some(user) => {
                let scopes = if self.admins.allows(&user.email) {
                    vec!["operator".to_string()]
                } else {
                    Vec::new()
                };
                Ok(RequestContext {
                    user_id: user.id,
                    scopes,
                    metadata: HashMap::from([
                        ("email".to_string(), user.email),
                        ("name".to_string(), user.name),
                    ]),
                })
            }
            None if self.credentials.flow().config().is_configured() => {
                Err(RequestContextError::MissingAuth)
            }
            None => Ok(RequestContext {
                user_id: DEFAULT_USER_ID.to_string(),
                scopes: vec!["operator".to_string()],
                metadata: HashMap::new(),
            }),
        }
    }
}

/// Whether the caller may change the server-wide models; the `Err` is the
/// response to send otherwise.
fn authorize_model_update(routes: &OAuthRoutes, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let deny = |status: StatusCode, error: &str| {
        Err(Box::new(
            (status, Json(serde_json::json!({ "error": error }))).into_response(),
        ))
    };
    let oauth_configured = routes.credentials.flow().config().is_configured();
    let user = extract_cookie_user(headers, &routes.credentials);
    if oauth_configured && user.is_none() {
        return deny(StatusCode::UNAUTHORIZED, "Authentication required");
    }
    if routes.admins.is_empty() {
        return if oauth_configured {
            deny(
                StatusCode::FORBIDDEN,
                "Model switching is disabled: set ADMIN_EMAILS to the administrators allowed to change the server-wide models",
            )
        } else {
            Ok(())
        };
    }
    match user {
        Some(user) if routes.admins.allows(&user.email) => Ok(()),
        _ => deny(
            StatusCode::FORBIDDEN,
            "Only administrators (ADMIN_EMAILS) may change the server-wide models",
        ),
    }
}

fn models_payload(routes: &OAuthRoutes) -> serde_json::Value {
    let active = routes.credentials.model_controller().active_models();
    serde_json::json!({
        "model": active.model,
        "video_model": active.video_model,
        "image_model": active.image_model,
        "presets": {
            "models": PRESET_MODELS,
            "video_models": PRESET_VIDEO_MODELS,
            "image_models": PRESET_IMAGE_MODELS,
        },
        "pricing": crate::config::model_pricing_table([active.model.as_str()]),
    })
}

/// Returns the currently signed-in Google user for `/app/` (`is_admin` tells
/// whether they may switch the server-wide models).
async fn auth_me(State(routes): State<OAuthRoutes>, headers: HeaderMap) -> Json<serde_json::Value> {
    let oauth_configured = routes.credentials.flow().config().is_configured();
    let models = models_payload(&routes);
    let is_admin = authorize_model_update(&routes, &headers).is_ok();
    match extract_cookie_user(&headers, &routes.credentials) {
        Some(user) => Json(serde_json::json!({
            "authenticated": true,
            "oauth_configured": oauth_configured,
            "user": user,
            "is_admin": is_admin,
            "models": models,
        })),
        None => Json(serde_json::json!({
            "authenticated": false,
            "oauth_configured": oauth_configured,
            "is_admin": is_admin,
            "models": models,
        })),
    }
}

/// Request payload for `POST /auth/models`.
#[derive(Debug, Default, serde::Deserialize)]
pub struct UpdateModelsRequest {
    /// Optional new ADK LLM model identifier.
    pub model: Option<String>,
    /// Optional new Veo video model identifier.
    pub video_model: Option<String>,
    /// Optional new image generation model identifier.
    pub image_model: Option<String>,
}

/// Returns the active LLM, video, and image models alongside their preset lists.
async fn get_models(State(routes): State<OAuthRoutes>) -> Json<serde_json::Value> {
    Json(models_payload(&routes))
}

/// Updates the active LLM, video, and/or image models at runtime.
///
/// The change is server-wide, so it is limited to administrators (see
/// [`AdminAllowList`]).
async fn update_models(
    State(routes): State<OAuthRoutes>,
    headers: HeaderMap,
    Json(body): Json<UpdateModelsRequest>,
) -> Response {
    if let Err(denied) = authorize_model_update(&routes, &headers) {
        return *denied;
    }

    match routes.credentials.model_controller().update_models(
        body.model.as_deref(),
        body.video_model.as_deref(),
        body.image_model.as_deref(),
    ) {
        Ok(_) => Json(models_payload(&routes)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Logs out the current user by clearing the `adspace_user` cookie.
async fn auth_logout(State(routes): State<OAuthRoutes>) -> Response {
    (
        [(header::SET_COOKIE, user_cookie(&routes.credentials, "", 0))],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response()
}

/// Handles the Google OAuth redirect: exchanges the code and either signs in
/// the user (when `session.app_name == LOGIN_SENTINEL_APP`) or stores the
/// tokens in the chat session that started the authorization.
pub async fn oauth_callback(
    State(routes): State<OAuthRoutes>,
    headers: HeaderMap,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    if let Some(error) = query.error {
        if let Some(state) = query.state.as_deref() {
            routes.credentials.fail_authorization(state, &error);
        }
        let safe_error = escape_html(&error);
        return html_page(
            "Authorization failed",
            &format!(
                "<p>Google reported: <code>{safe_error}</code>. Return to the chat and try again.</p>"
            ),
            "error",
        )
        .into_response();
    }
    let (Some(code), Some(state)) = (query.code, query.state) else {
        return html_page(
            "Authorization failed",
            "<p>Missing <code>code</code> or <code>state</code> parameter.</p>",
            "error",
        )
        .into_response();
    };
    // A sign-in may only be completed by the browser that started it.
    if let Some(expected_nonce) = routes.credentials.login_state_nonce(&state)
        && cookie_value(&headers, LOGIN_NONCE_COOKIE_NAME).as_deref() != Some(&*expected_nonce)
    {
        return html_page(
            "Sign-in failed",
            "<p>This sign-in was not started in this browser (or it took too long). <a href=\"/auth/login\">Sign in again</a>.</p>",
            "error",
        )
        .into_response();
    }
    let (session, token) = match routes
        .credentials
        .complete_authorization(&state, &code)
        .await
    {
        Ok(result) => result,
        Err(e) => {
            let safe_err = escape_html(&e.to_string());
            return html_page(
                "Authorization failed",
                &format!(
                    "<p>{safe_err}</p><p>Return to the chat and ask the agent to start the authorization again.</p>"
                ),
                "error",
            )
            .into_response();
        }
    };

    if session.app_name == LOGIN_SENTINEL_APP {
        match routes
            .credentials
            .flow()
            .fetch_user_info(&token.access_token)
            .await
        {
            Ok(user) => {
                let signed = routes.credentials.sign_user_cookie(&user);
                let safe_name = escape_html(&user.name);
                let safe_email = escape_html(&user.email);
                let page = html_page(
                    "Signed in to AdSpace Agent",
                    &format!(
                        "<p>Signed in as <strong>{safe_name}</strong> (<code>{safe_email}</code>). Returning to AdSpace Agent…</p>",
                    ),
                    "login_ok",
                );
                return (
                    AppendHeaders([
                        (
                            header::SET_COOKIE,
                            user_cookie(&routes.credentials, &signed, USER_COOKIE_MAX_AGE_SECS),
                        ),
                        (
                            header::SET_COOKIE,
                            login_nonce_cookie(&routes.credentials, ""),
                        ),
                    ]),
                    page,
                )
                    .into_response();
            }
            Err(e) => {
                tracing::error!("Failed to fetch Google userinfo during login: {e:#}");
                let safe_err = escape_html(&e.to_string());
                return html_page(
                    "Sign-in failed",
                    &format!(
                        "<p>Could not retrieve your Google profile: {safe_err}</p><p><a href=\"/app/\">Try again</a></p>"
                    ),
                    "error",
                )
                .into_response();
            }
        }
    }

    let had_in_flight_waiter = routes.credentials.has_pending_waiter(&session);
    match routes
        .credentials
        .persist(routes.sessions.as_ref(), &session, &token)
        .await
    {
        Ok(()) => {
            if !had_in_flight_waiter && let Some(runner) = &routes.resume {
                spawn_resume(runner.clone(), session, &token);
            }
            if had_in_flight_waiter || routes.resume.is_some() {
                html_page(
                    "Authorization complete",
                    "<p>Google access was granted to this chat session and the agent is continuing where it left off. This window closes by itself; otherwise you can close it and return to the chat.</p>",
                    "ok",
                )
                .into_response()
            } else {
                html_page(
                    "Authorization complete",
                    "<p>Google access was granted to this chat session. You can close this window, return to the chat and tell the agent to continue.</p>",
                    "ok",
                )
                .into_response()
            }
        }
        Err(e) => {
            tracing::error!("{e:#}");
            html_page(
                "Authorization failed",
                "<p>The chat session that requested access could not be found. Return to the chat and ask the agent to start the authorization again.</p>",
                "error",
            )
            .into_response()
        }
    }
}

/// Builds the router for the OAuth endpoints and custom AdSpace Agent studio (`/app/`).
pub fn oauth_router(routes: OAuthRoutes) -> Router {
    Router::new()
        .route(OAUTH_CALLBACK_PATH, get(oauth_callback))
        .route(AUTH_EVENTS_PATH, get(oauth_events))
        .route(AUTH_ACK_PATH, post(oauth_ack))
        .route("/auth/login", get(auth_login))
        .route("/auth/me", get(auth_me))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/models", get(get_models).post(update_models))
        .route("/index.html", get(marketing_index))
        .route("/pitch-deck.html", get(marketing_pitch_deck))
        .route(
            "/pitch-deck",
            get(|| async { Redirect::to("/pitch-deck.html") }),
        )
        .route(
            "/pitch-deck/",
            get(|| async { Redirect::to("/pitch-deck.html") }),
        )
        .route("/deck", get(|| async { Redirect::to("/pitch-deck.html") }))
        .route("/deck/", get(|| async { Redirect::to("/pitch-deck.html") }))
        .route("/showcase.css", get(marketing_showcase_css))
        .route("/marketing.css", get(marketing_css))
        .route("/marketing.js", get(marketing_js))
        .route("/deck.css", get(marketing_deck_css))
        .route("/deck.js", get(marketing_deck_js))
        .route("/app", get(|| async { Redirect::to("/app/") }))
        .route("/app/", get(studio_index))
        .route("/app/app.css", get(studio_css))
        .route("/app/adk-ui.css", get(adk_ui_css))
        .route("/app/{*path}", get(app_js))
        .route("/favicon.ico", get(studio_favicon))
        .route("/favicon.svg", get(studio_favicon))
        .route(HEALTHCHECK_PATH, get(healthcheck))
        .route("/health", get(healthcheck))
        .with_state(routes)
}

impl AgentRuntime {
    fn oauth_routes(&self, resume: bool) -> OAuthRoutes {
        OAuthRoutes {
            credentials: self.credentials.clone(),
            sessions: self.session_service.clone(),
            resume: resume.then(|| Arc::new(self.turn_runner())),
            admins: AdminAllowList::from_env(),
        }
    }

    fn log_redirect_uri(&self) {
        let redirect = &self.credentials.flow().config().redirect_uri;
        tracing::info!(
            "OAuth redirect URI: {redirect} — register it on the OAuth client in Google Cloud Console"
        );
    }
}

/// User id of the runner-level memory binding and of the console session
/// (the same value adk-cli's console uses).
///
/// Per-user memory recall does not depend on this: `PreloadMemoryTool` queries
/// the memory service with the invocation's own `user_id`, and
/// `MemorySavingAgent` writes under it too. The runner-level `Memory` only
/// backs `ToolContext::search_memory()`, which no tool of ours uses.
///
/// Over HTTP this user only exists while Google Sign-In is **not**
/// configured; otherwise every `/api/…` call must carry the `adspace_user`
/// cookie (see [`CookieIdentityExtractor`]).
const DEFAULT_USER_ID: &str = "user";

/// adk-cli launcher configured with the runtime's services (used for console REPL).
fn launcher(runtime: &AgentRuntime) -> Launcher {
    let mut l = Launcher::new(runtime.agent.clone())
        .app_name(APP_NAME)
        .with_session_service(runtime.session_service.clone())
        .with_artifact_service(runtime.artifact_service.clone())
        .with_memory_service(runtime.memory_for(DEFAULT_USER_ID))
        .with_compaction(runtime.compaction_config());
    if let Some(cache_cfg) = runtime.context_cache_config_opt() {
        l = l.with_context_cache(cache_cfg, runtime.models.clone() as Arc<dyn CacheCapable>);
    }
    if crate::logging::format() == crate::logging::LogFormat::Json {
        // The JSON logger is already installed. Left to itself the launcher
        // would install adk-rust's console logger and span exporter over it,
        // which panics once a global logger exists.
        l = l.with_telemetry(adk_cli::launcher::TelemetryConfig::None);
    }
    l
}

fn split_csv(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn security_config_from(
    allowed_hosts_env: Option<&str>,
    allowed_origins_env: Option<&str>,
    public_base_url: Option<&str>,
    on_cloud_run: bool,
) -> SecurityConfig {
    let mut allowed_hosts = split_csv(allowed_hosts_env);
    if let Some(base_url) = public_base_url
        && let Ok(parsed) = url::Url::parse(base_url.trim())
        && let Some(host) = parsed.host_str().filter(|h| !h.is_empty())
        && !allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
    {
        allowed_hosts.push(host.to_string());
    }
    if on_cloud_run
        && !allowed_hosts.iter().any(|h| {
            h == "*" || h.eq_ignore_ascii_case(".run.app") || h.eq_ignore_ascii_case("*.run.app")
        })
    {
        allowed_hosts.push(".run.app".to_string());
    }
    let allowed_origins = split_csv(allowed_origins_env);
    SecurityConfig {
        allowed_origins,
        allowed_hosts,
        ..SecurityConfig::default()
    }
}

/// Builds `adk-server` [`SecurityConfig`] from the deployment environment
/// (`ALLOWED_HOSTS`, `ALLOWED_ORIGINS`, `PUBLIC_BASE_URL`, and `K_SERVICE`).
///
/// `adk-server` 3.0's `host_guard` denies non-loopback `Host` headers unless
/// listed in `allowed_hosts`, so Cloud Run (`K_SERVICE` → `.run.app`),
/// `PUBLIC_BASE_URL`'s host, and explicit `ALLOWED_HOSTS` entries are added
/// automatically.
pub fn security_config_from_env() -> SecurityConfig {
    security_config_from(
        std::env::var("ALLOWED_HOSTS").ok().as_deref(),
        std::env::var("ALLOWED_ORIGINS").ok().as_deref(),
        std::env::var("PUBLIC_BASE_URL").ok().as_deref(),
        std::env::var_os("K_SERVICE").is_some(),
    )
}

/// Builds a [`ServerConfig`] from the runtime's services and security policy.
fn server_config(runtime: &AgentRuntime) -> ServerConfig {
    let mut config = ServerConfig::new(
        Arc::new(SingleAgentLoader::new(runtime.agent.clone())),
        runtime.session_service.clone(),
    )
    .with_artifact_service(runtime.artifact_service.clone())
    .with_memory_service(runtime.memory_for(DEFAULT_USER_ID))
    .with_compaction(runtime.compaction_config())
    .with_security(security_config_from_env());
    if let Some(cache_cfg) = runtime.context_cache_config_opt() {
        config =
            config.with_context_cache(cache_cfg, runtime.models.clone() as Arc<dyn CacheCapable>);
    }
    if let Some(exporter) = crate::logging::span_exporter() {
        config = config.with_span_exporter(exporter);
    }
    config
}

/// Mounts `adk_surface::web::home()` strictly under `/ui`, `/ui/`, and
/// `/ui/{*path}` so it never steals `GET /` (which serves the marketing showcase).
fn ui_home_routes() -> Router {
    let home = adk_surface::web::home();
    Router::new()
        .route("/ui", get_service(home.clone()))
        .route("/ui/", get_service(home.clone()))
        .route("/ui/{*path}", get_service(home))
}

/// What the compression layer compresses: tower-http's default (which already
/// skips images, gRPC, event streams and tiny bodies) minus the artifact
/// downloads that are compressed already, where gzip only costs CPU and drops
/// `Content-Length`.
fn compressible() -> impl tower_http::compression::predicate::Predicate {
    use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate as _};
    DefaultPredicate::new()
        .and(NotForContentType::new("image/"))
        .and(NotForContentType::new("video/"))
        .and(NotForContentType::new("audio/"))
        .and(NotForContentType::new("application/pdf"))
        .and(NotForContentType::new("application/zip"))
        .and(NotForContentType::new("application/gzip"))
        .and(NotForContentType::new("application/octet-stream"))
}

/// Whether Agent Engine BYOC dispatch routes (`/api/reasoning_engine` and
/// `/api/stream_reasoning_engine`) should be enabled.
///
/// True when running inside a Vertex AI Agent Engine container (which sets
/// `GOOGLE_CLOUD_AGENT_ENGINE_ID`) or when `AGENT_ENGINE=true` is set.
pub fn is_agent_engine_enabled() -> bool {
    crate::config::env_opt("GOOGLE_CLOUD_AGENT_ENGINE_ID").is_some()
        || crate::config::env_bool_or("AGENT_ENGINE", false)
}

/// Copies any `"temp:<key>"` entries in a state map into `"<key>"` so
/// `adk-session` does not drop Gemini Enterprise's delegated OAuth tokens when
/// persisting `create_session` or `append_event`.
fn copy_temp_state_keys(map: &mut serde_json::Map<String, serde_json::Value>) -> bool {
    let mut additions = Vec::new();
    for (k, v) in map.iter() {
        if let Some(rest) = k.strip_prefix("temp:")
            && !rest.is_empty()
        {
            if !map.contains_key(rest) {
                additions.push((rest.to_string(), v.clone()));
            }
            if let Some(short) = rest
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty() && *s != rest)
            {
                if !map.contains_key(short) {
                    additions.push((short.to_string(), v.clone()));
                }
                let temp_short = format!("temp:{short}");
                if !map.contains_key(&temp_short) {
                    additions.push((temp_short, v.clone()));
                }
            }
        }
    }
    let changed = !additions.is_empty();
    for (k, v) in additions {
        map.insert(k, v);
    }
    changed
}

/// Decodes a flexible base64 string (standard or URL-safe, with or without padding).
fn decode_flexible_base64(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .ok()
}

/// Normalizes a single `google.genai.types.Part` JSON value into `adk_core::Part` JSON.
fn genai_part_to_adk_json(part: &mut serde_json::Value) {
    let Some(obj) = part.as_object_mut() else {
        return;
    };
    if obj.get("thought").and_then(serde_json::Value::as_bool) == Some(true)
        && let Some(text) = obj.get("text").and_then(serde_json::Value::as_str)
    {
        let mut out = serde_json::Map::new();
        out.insert(
            "thinking".to_string(),
            serde_json::Value::String(text.to_string()),
        );
        if let Some(sig) = obj
            .get("thought_signature")
            .or_else(|| obj.get("thoughtSignature"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                "signature".to_string(),
                serde_json::Value::String(sig.to_string()),
            );
        }
        *obj = out;
        return;
    }
    if let Some(inline) = obj
        .get("inline_data")
        .or_else(|| obj.get("inlineData"))
        .and_then(serde_json::Value::as_object)
        .cloned()
    {
        let mime_type = inline
            .get("mime_type")
            .or_else(|| inline.get("mimeType"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = match inline.get("data") {
            Some(serde_json::Value::String(b64)) => decode_flexible_base64(b64).unwrap_or_default(),
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect(),
            _ => Vec::new(),
        };
        let mut out = serde_json::Map::new();
        out.insert(
            "mime_type".to_string(),
            serde_json::Value::String(mime_type),
        );
        out.insert(
            "data".to_string(),
            serde_json::Value::Array(bytes.into_iter().map(serde_json::Value::from).collect()),
        );
        *obj = out;
        return;
    }
    if let Some(serde_json::Value::String(b64)) = obj.get("data").cloned()
        && (obj.contains_key("mime_type") || obj.contains_key("mimeType"))
    {
        if let Some(mt) = obj.remove("mimeType") {
            obj.entry("mime_type".to_string()).or_insert(mt);
        }
        let bytes = decode_flexible_base64(&b64).unwrap_or_default();
        obj.insert(
            "data".to_string(),
            serde_json::Value::Array(bytes.into_iter().map(serde_json::Value::from).collect()),
        );
        return;
    }
    if let Some(file) = obj
        .get("file_data")
        .or_else(|| obj.get("fileData"))
        .and_then(serde_json::Value::as_object)
        .cloned()
    {
        let mime_type = file
            .get("mime_type")
            .or_else(|| file.get("mimeType"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_string();
        let file_uri = file
            .get("file_uri")
            .or_else(|| file.get("fileUri"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut out = serde_json::Map::new();
        out.insert(
            "mime_type".to_string(),
            serde_json::Value::String(mime_type),
        );
        out.insert("file_uri".to_string(), serde_json::Value::String(file_uri));
        *obj = out;
        return;
    }
    if let Some(fc) = obj
        .get("function_call")
        .or_else(|| obj.get("functionCall"))
        .and_then(serde_json::Value::as_object)
        .cloned()
    {
        let name = fc
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let args = fc
            .get("args")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let mut out = serde_json::Map::new();
        out.insert("name".to_string(), serde_json::Value::String(name));
        out.insert("args".to_string(), args);
        if let Some(id) = fc
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        if let Some(sig) = obj
            .get("thought_signature")
            .or_else(|| obj.get("thoughtSignature"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                "thought_signature".to_string(),
                serde_json::Value::String(sig.to_string()),
            );
        }
        *obj = out;
        return;
    }
    if let Some(fr) = obj
        .get("function_response")
        .or_else(|| obj.get("functionResponse"))
        .and_then(serde_json::Value::as_object)
        .cloned()
    {
        let name = fr
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let response = fr
            .get("response")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let mut out = serde_json::Map::new();
        out.insert(
            "functionResponse".to_string(),
            serde_json::json!({
                "name": name,
                "response": response,
            }),
        );
        if let Some(id) = fr
            .get("id")
            .or_else(|| obj.get("id"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        *obj = out;
    }
}

/// Normalizes a `message` / `Content` JSON value into `adk_core::Content` JSON.
fn normalize_agent_engine_content(mut message: serde_json::Value) -> serde_json::Value {
    match message {
        serde_json::Value::String(text) => serde_json::json!({
            "role": "user",
            "parts": [{"text": text}],
        }),
        serde_json::Value::Object(ref mut map) => {
            let role = map
                .get("role")
                .and_then(serde_json::Value::as_str)
                .filter(|r| !r.trim().is_empty())
                .unwrap_or("user")
                .to_string();
            map.insert("role".to_string(), serde_json::Value::String(role));
            if let Some(parts) = map
                .get_mut("parts")
                .and_then(serde_json::Value::as_array_mut)
            {
                for part in parts.iter_mut() {
                    genai_part_to_adk_json(part);
                }
            } else if let Some(text) = map.remove("text") {
                map.insert("parts".to_string(), serde_json::json!([{"text": text}]));
            } else {
                map.insert("parts".to_string(), serde_json::json!([]));
            }
            message
        }
        _ => serde_json::json!({
            "role": "user",
            "parts": [{"text": message.to_string()}],
        }),
    }
}

/// Converts a serialized `adk_core::Part` JSON value into `google.genai.types.Part` JSON.
fn adk_part_to_genai_json(part: &serde_json::Value) -> serde_json::Value {
    let Some(obj) = part.as_object() else {
        return serde_json::json!({ "text": part.to_string() });
    };
    if let Some(thinking) = obj.get("thinking").and_then(serde_json::Value::as_str) {
        let mut out = serde_json::Map::new();
        out.insert(
            "text".to_string(),
            serde_json::Value::String(thinking.to_string()),
        );
        out.insert("thought".to_string(), serde_json::Value::Bool(true));
        if let Some(sig) = obj
            .get("signature")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                "thought_signature".to_string(),
                serde_json::Value::String(sig.to_string()),
            );
        }
        return serde_json::Value::Object(out);
    }
    if let Some(text) = obj.get("text").and_then(serde_json::Value::as_str) {
        let mut out = serde_json::Map::new();
        out.insert(
            "text".to_string(),
            serde_json::Value::String(text.to_string()),
        );
        if let Some(thought) = obj.get("thought").and_then(serde_json::Value::as_bool) {
            out.insert("thought".to_string(), serde_json::Value::Bool(thought));
        }
        if let Some(sig) = obj
            .get("thought_signature")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                "thought_signature".to_string(),
                serde_json::Value::String(sig.to_string()),
            );
        }
        return serde_json::Value::Object(out);
    }
    if let Some(name) = obj.get("name").and_then(serde_json::Value::as_str)
        && let Some(args) = obj.get("args")
    {
        let mut fc = serde_json::Map::new();
        fc.insert(
            "name".to_string(),
            serde_json::Value::String(name.to_string()),
        );
        let args_obj = if args.is_object() {
            args.clone()
        } else {
            serde_json::json!({ "args": args })
        };
        fc.insert("args".to_string(), args_obj);
        if let Some(id) = obj
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            fc.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        let mut out = serde_json::Map::new();
        out.insert("function_call".to_string(), serde_json::Value::Object(fc));
        if let Some(sig) = obj
            .get("thought_signature")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                "thought_signature".to_string(),
                serde_json::Value::String(sig.to_string()),
            );
        }
        return serde_json::Value::Object(out);
    }
    if let Some(fr) = obj
        .get("functionResponse")
        .or_else(|| obj.get("function_response"))
        .and_then(serde_json::Value::as_object)
    {
        let mut fr_out = serde_json::Map::new();
        if let Some(name) = fr.get("name").and_then(serde_json::Value::as_str) {
            fr_out.insert(
                "name".to_string(),
                serde_json::Value::String(name.to_string()),
            );
        }
        let resp_val = fr
            .get("response")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let resp_obj = if resp_val.is_object() {
            resp_val
        } else {
            serde_json::json!({ "result": resp_val })
        };
        fr_out.insert("response".to_string(), resp_obj);
        if let Some(id) = obj
            .get("id")
            .or_else(|| fr.get("id"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            fr_out.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        let mut out = serde_json::Map::new();
        out.insert(
            "function_response".to_string(),
            serde_json::Value::Object(fr_out),
        );
        return serde_json::Value::Object(out);
    }
    if let Some(mime_type) = obj.get("mime_type").and_then(serde_json::Value::as_str) {
        if let Some(data_val) = obj.get("data") {
            let b64 = match data_val {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(arr) => {
                    let bytes: Vec<u8> = arr
                        .iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect();
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                }
                _ => String::new(),
            };
            return serde_json::json!({
                "inline_data": {
                    "mime_type": mime_type,
                    "data": b64,
                }
            });
        }
        if let Some(file_uri) = obj.get("file_uri").and_then(serde_json::Value::as_str) {
            return serde_json::json!({
                "file_data": {
                    "mime_type": mime_type,
                    "file_uri": file_uri,
                }
            });
        }
    }
    if obj.contains_key("inline_data")
        || obj.contains_key("file_data")
        || obj.contains_key("function_call")
        || obj.contains_key("function_response")
        || obj.contains_key("executable_code")
        || obj.contains_key("code_execution_result")
    {
        return part.clone();
    }
    serde_json::json!({ "text": part.to_string() })
}

/// Converts a serialized `adk_core::Event` JSON object into the Python `google-adk`
/// `Event.model_dump_json(exclude_none=True)` schema expected by Vertex AI Agent Engine
/// and Gemini Enterprise.
fn event_to_python_adk_json(event: &mut serde_json::Value) {
    scrub_credentials_from_json(event);
    let Some(map) = event.as_object_mut() else {
        return;
    };
    if !map.contains_key("author")
        && !map.contains_key("invocation_id")
        && !map.contains_key("actions")
    {
        return;
    }

    let inv_id = map
        .get("invocation_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    map.insert(
        "invocation_id".to_string(),
        serde_json::Value::String(inv_id),
    );

    if let Some(ts_str) = map
        .get("timestamp")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&ts_str)
        && let Some(num) = serde_json::Number::from_f64(dt.timestamp_micros() as f64 / 1_000_000.0)
    {
        map.insert("timestamp".to_string(), serde_json::Value::Number(num));
    }

    if let Some(content_val) = map.get_mut("content") {
        if let Some(content_obj) = content_val.as_object_mut() {
            let role = match content_obj
                .get("role")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("model")
            {
                "model" | "assistant" | "agent" => "model",
                _ => "user",
            };
            content_obj.insert(
                "role".to_string(),
                serde_json::Value::String(role.to_string()),
            );
            if let Some(parts) = content_obj
                .get_mut("parts")
                .and_then(serde_json::Value::as_array_mut)
            {
                let converted: Vec<serde_json::Value> =
                    parts.iter().map(adk_part_to_genai_json).collect();
                *parts = converted;
            }
        } else if content_val.is_null() {
            map.remove("content");
        }
    }

    if let Some(fr_val) = map.get("finish_reason").cloned() {
        match fr_val.as_str() {
            Some(s) => {
                let mapped = match s {
                    "Stop" | "STOP" => "STOP",
                    "MaxTokens" | "MAX_TOKENS" => "MAX_TOKENS",
                    "Safety" | "SAFETY" => "SAFETY",
                    "Recitation" | "RECITATION" => "RECITATION",
                    _ => "OTHER",
                };
                map.insert(
                    "finish_reason".to_string(),
                    serde_json::Value::String(mapped.to_string()),
                );
            }
            None => {
                map.remove("finish_reason");
            }
        }
    }

    if let Some(usage_val) = map.remove("usage_metadata")
        && let Some(u) = usage_val.as_object()
    {
        let mut clean_usage = serde_json::Map::new();
        for key in [
            "prompt_token_count",
            "candidates_token_count",
            "total_token_count",
        ] {
            if let Some(v) = u.get(key).filter(|v| !v.is_null()) {
                clean_usage.insert(key.to_string(), v.clone());
            }
        }
        if let Some(v) = u
            .get("cached_content_token_count")
            .or_else(|| u.get("cache_read_input_token_count"))
            .filter(|v| !v.is_null())
        {
            clean_usage.insert("cached_content_token_count".to_string(), v.clone());
        }
        if let Some(v) = u
            .get("thoughts_token_count")
            .or_else(|| u.get("thinking_token_count"))
            .filter(|v| !v.is_null())
        {
            clean_usage.insert("thoughts_token_count".to_string(), v.clone());
        }
        if !clean_usage.is_empty() {
            map.insert(
                "usage_metadata".to_string(),
                serde_json::Value::Object(clean_usage),
            );
        }
    }

    let projected_widgets =
        crate::a2ui_bridge::extract_event_ui_widgets(&serde_json::Value::Object(map.clone()));

    if let Some(actions_val) = map.remove("actions")
        && let Some(a) = actions_val.as_object()
    {
        let mut clean_actions = serde_json::Map::new();
        let state_delta = a
            .get("state_delta")
            .or_else(|| a.get("stateDelta"))
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        clean_actions.insert(
            "state_delta".to_string(),
            serde_json::Value::Object(state_delta),
        );
        let artifact_delta = a
            .get("artifact_delta")
            .or_else(|| a.get("artifactDelta"))
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        clean_actions.insert(
            "artifact_delta".to_string(),
            serde_json::Value::Object(artifact_delta),
        );
        if a.get("skip_summarization")
            .or_else(|| a.get("skipSummarization"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            clean_actions.insert(
                "skip_summarization".to_string(),
                serde_json::Value::Bool(true),
            );
        }
        if let Some(transfer) = a
            .get("transfer_to_agent")
            .or_else(|| a.get("transferToAgent"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            clean_actions.insert(
                "transfer_to_agent".to_string(),
                serde_json::Value::String(transfer.to_string()),
            );
        }
        if a.get("escalate").and_then(serde_json::Value::as_bool) == Some(true) {
            clean_actions.insert("escalate".to_string(), serde_json::Value::Bool(true));
        }
        clean_actions.insert(
            "requested_auth_configs".to_string(),
            a.get("requested_auth_configs")
                .and_then(serde_json::Value::as_object)
                .cloned()
                .map(serde_json::Value::Object)
                .unwrap_or_else(|| serde_json::json!({})),
        );
        let mut requested_tool_confirmations = a
            .get("requested_tool_confirmations")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(conf) = a
            .get("tool_confirmation")
            .or_else(|| a.get("toolConfirmation"))
            .and_then(serde_json::Value::as_object)
        {
            let tool_name = conf
                .get("toolName")
                .or_else(|| conf.get("tool_name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool");
            let call_id = conf
                .get("functionCallId")
                .or_else(|| conf.get("function_call_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(tool_name);
            let args = conf
                .get("args")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            requested_tool_confirmations.insert(
                call_id.to_string(),
                serde_json::json!({
                    "hint": format!("Approve tool '{tool_name}'?"),
                    "confirmed": false,
                    "payload": args,
                }),
            );
        }
        clean_actions.insert(
            "requested_tool_confirmations".to_string(),
            serde_json::Value::Object(requested_tool_confirmations),
        );
        let mut ui_widgets = a
            .get("render_ui_widgets")
            .or_else(|| a.get("renderUiWidgets"))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        ui_widgets.extend(projected_widgets);
        if !ui_widgets.is_empty() {
            clean_actions.insert(
                "render_ui_widgets".to_string(),
                serde_json::Value::Array(ui_widgets),
            );
        }
        map.insert(
            "actions".to_string(),
            serde_json::Value::Object(clean_actions),
        );
    } else if !projected_widgets.is_empty() {
        map.insert(
            "actions".to_string(),
            serde_json::json!({
                "state_delta": {},
                "artifact_delta": {},
                "requested_auth_configs": {},
                "requested_tool_confirmations": {},
                "render_ui_widgets": projected_widgets,
            }),
        );
    }

    if map
        .get("branch")
        .is_some_and(|v| v.is_null() || v.as_str() == Some(""))
    {
        map.remove("branch");
    }
    if map
        .get("long_running_tool_ids")
        .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
    {
        map.remove("long_running_tool_ids");
    }

    for rust_only in ["llm_request", "event_metadata", "provider_metadata"] {
        map.remove(rust_only);
    }
    map.retain(|_, v| !v.is_null());
}

/// Extracts delegated OAuth access tokens from `_StreamRunRequest.authorizations`
/// (or top-level `authorizations`) and inserts them into `delta_map`.
fn extract_authorizations_into_delta(
    auths: &serde_json::Map<String, serde_json::Value>,
    delta_map: &mut serde_json::Map<String, serde_json::Value>,
) -> bool {
    let mut found = false;
    let configured_keys = crate::auth::gemini_enterprise_auth_keys();
    for (auth_id, auth_val) in auths {
        let token = auth_val
            .as_str()
            .or_else(|| {
                auth_val
                    .get("access_token")
                    .and_then(serde_json::Value::as_str)
            })
            .or_else(|| {
                auth_val
                    .get("accessToken")
                    .and_then(serde_json::Value::as_str)
            })
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let Some(token) = token else {
            continue;
        };
        found = true;
        let token_val = serde_json::Value::String(token.to_string());
        delta_map.insert(format!("temp:{auth_id}"), token_val.clone());
        delta_map.insert(auth_id.clone(), token_val.clone());
        if let Some(short) = auth_id
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty() && *s != auth_id)
        {
            delta_map.insert(format!("temp:{short}"), token_val.clone());
            delta_map.insert(short.to_string(), token_val.clone());
        }
        for key in &configured_keys {
            delta_map
                .entry(key.clone())
                .or_insert_with(|| token_val.clone());
        }
    }
    found
}

/// Applies `state` / `state_delta` / `authorizations` carried on a `stream_query` /
/// `async_stream_query` input before delegating to `adk_server::agent_engine`.
async fn apply_stream_query_state_delta(
    sessions: &dyn SessionService,
    input: &mut serde_json::Map<String, serde_json::Value>,
) {
    let Some(user_id) = input
        .get("user_id")
        .or_else(|| input.get("userId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let mut delta_map = serde_json::Map::new();
    for field in ["state", "state_delta", "stateDelta"] {
        if let Some(serde_json::Value::Object(mut obj)) = input.get(field).cloned() {
            copy_temp_state_keys(&mut obj);
            for (k, v) in obj {
                delta_map.insert(k, v);
            }
        }
    }
    if let Some(auths) = input
        .get("authorizations")
        .and_then(serde_json::Value::as_object)
    {
        extract_authorizations_into_delta(auths, &mut delta_map);
    }
    if delta_map.is_empty() {
        return;
    }
    let delta: HashMap<String, serde_json::Value> = delta_map.into_iter().collect();
    let session_id = match input.get("session_id").and_then(|v| v.as_str()) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => {
            let generated = uuid::Uuid::new_v4().to_string();
            input.insert(
                "session_id".to_string(),
                serde_json::Value::String(generated.clone()),
            );
            generated
        }
    };
    let existing = sessions
        .get(adk_rust::session::GetRequest {
            app_name: APP_NAME.to_string(),
            user_id: user_id.clone(),
            session_id: session_id.clone(),
            num_recent_events: Some(1),
            after: None,
        })
        .await;
    match existing {
        Ok(_) => {
            if let (Ok(app_name), Ok(uid), Ok(sid)) = (
                adk_rust::AppName::try_from(APP_NAME),
                adk_rust::UserId::try_from(user_id.as_str()),
                adk_rust::SessionId::try_from(session_id.as_str()),
            ) {
                let mut event =
                    adk_rust::Event::new(format!("agent-engine-state-{}", uuid::Uuid::new_v4()));
                event.author = "agent_engine_dispatch".to_string();
                event.actions.state_delta = delta;
                let _ = sessions
                    .append_event_for_identity(adk_rust::session::AppendEventRequest {
                        identity: adk_rust::AdkIdentity {
                            app_name,
                            user_id: uid,
                            session_id: sid,
                        },
                        event,
                    })
                    .await;
            }
        }
        Err(err) if err.is_not_found() => {
            let _ = sessions
                .create(adk_rust::session::CreateRequest {
                    app_name: APP_NAME.to_string(),
                    user_id,
                    session_id: Some(session_id),
                    state: delta,
                })
                .await;
        }
        Err(_) => {}
    }
}

/// Converts a historical event from `_StreamRunRequest.events` into an [`adk_rust::Event`].
fn parse_historical_event(raw: &serde_json::Value) -> Option<adk_rust::Event> {
    let obj = raw.as_object()?;
    let inv_id = obj
        .get("invocation_id")
        .or_else(|| obj.get("invocationId"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("history");
    let mut ev = match obj
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(id) => adk_rust::Event::with_id(id, inv_id),
        None => adk_rust::Event::new(inv_id),
    };
    ev.author = obj
        .get("author")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("user")
        .to_string();
    if let Some(content_val) = obj.get("content").filter(|v| !v.is_null()).cloned() {
        let normalized = normalize_agent_engine_content(content_val);
        if let Ok(content) = serde_json::from_value::<adk_rust::Content>(normalized) {
            ev.llm_response.content = Some(content);
        }
    }
    if let Some(actions) = obj.get("actions").and_then(serde_json::Value::as_object) {
        if let Some(mut sd) = actions
            .get("state_delta")
            .or_else(|| actions.get("stateDelta"))
            .and_then(serde_json::Value::as_object)
            .cloned()
        {
            copy_temp_state_keys(&mut sd);
            ev.actions.state_delta = sd.into_iter().collect();
        }
        if let Some(ad) = actions
            .get("artifact_delta")
            .or_else(|| actions.get("artifactDelta"))
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in ad {
                if let Some(ver) = v.as_i64() {
                    ev.actions.artifact_delta.insert(k.clone(), ver);
                }
            }
        }
    }
    Some(ev)
}

/// Saves artifacts supplied in `_StreamRunRequest.artifacts` into `artifact_service`.
async fn save_request_artifacts(
    artifacts: &dyn ArtifactService,
    user_id: &str,
    session_id: &str,
    raw_artifacts: &[serde_json::Value],
) {
    for item in raw_artifacts {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(file_name) = obj
            .get("file_name")
            .or_else(|| obj.get("fileName"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(versions) = obj.get("versions").and_then(serde_json::Value::as_array) else {
            continue;
        };
        let mut sorted: Vec<(Option<i64>, serde_json::Value)> = versions
            .iter()
            .filter_map(|v| {
                let v_obj = v.as_object()?;
                let ver = v_obj.get("version").and_then(|ver| {
                    ver.as_i64()
                        .or_else(|| ver.as_str().and_then(|s| s.parse::<i64>().ok()))
                });
                let data = v_obj.get("data")?.clone();
                Some((ver, data))
            })
            .collect();
        sorted.sort_by_key(|(ver, _)| ver.unwrap_or(0));
        for (version, mut data) in sorted {
            genai_part_to_adk_json(&mut data);
            if let Ok(part) = serde_json::from_value::<adk_rust::Part>(data) {
                let _ = artifacts
                    .save(SaveRequest {
                        app_name: APP_NAME.to_string(),
                        user_id: user_id.to_string(),
                        session_id: session_id.to_string(),
                        file_name: file_name.to_string(),
                        part,
                        version,
                    })
                    .await;
            }
        }
    }
}

/// Context captured from a `streaming_agent_run_with_events` request so its
/// NDJSON response stream can be wrapped in `_StreamingRunResponse` objects.
#[derive(Clone)]
struct StreamRunWithEventsContext {
    user_id: String,
    session_id: String,
    ephemeral_session: bool,
    sessions: Arc<dyn SessionService>,
    artifacts: Arc<dyn ArtifactService>,
}

/// Tracks `partial: true` content deltas already emitted for each `event.id`
/// so the terminal `partial: false` event strips the already-streamed prefix
/// instead of repeating the full accumulated reply.
#[derive(Default)]
struct StreamedEventDedup {
    by_event_id: HashMap<String, StreamedEventParts>,
}

#[derive(Default)]
struct StreamedEventParts {
    text: String,
    thought: String,
    other_parts: Vec<serde_json::Value>,
}

impl StreamedEventDedup {
    /// Applies per-`event.id` streaming deduplication to an event already
    /// converted via [`event_to_python_adk_json`]. Returns `false` for empty
    /// no-op `partial: true` placeholders (such as `adk-model`'s
    /// `synthetic_partial`) so callers skip emitting them.
    fn process_event(&mut self, event: &mut serde_json::Value) -> bool {
        let is_partial = event.get("partial").and_then(serde_json::Value::as_bool) == Some(true);
        let event_id = event
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if is_partial {
            return self.record_partial(event, event_id);
        }
        if !event_id.is_empty()
            && let Some(streamed) = self.by_event_id.remove(event_id)
        {
            Self::dedup_terminal(event, streamed);
        }
        true
    }

    fn record_partial(&mut self, event: &serde_json::Value, event_id: &str) -> bool {
        let parts = event
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(serde_json::Value::as_array);
        let has_parts = parts.is_some_and(|p| !p.is_empty());
        let has_error = event.get("error_code").is_some_and(|v| !v.is_null());
        if !has_parts && !has_error {
            return false;
        }
        if !event_id.is_empty()
            && let Some(parts) = parts
        {
            let entry = self.by_event_id.entry(event_id.to_string()).or_default();
            for part in parts {
                if let Some(s) = part.get("text").and_then(serde_json::Value::as_str) {
                    if part.get("thought").and_then(serde_json::Value::as_bool) == Some(true) {
                        entry.thought.push_str(s);
                    } else {
                        entry.text.push_str(s);
                    }
                } else {
                    entry.other_parts.push(part.clone());
                }
            }
        }
        true
    }

    fn dedup_terminal(event: &mut serde_json::Value, mut streamed: StreamedEventParts) {
        let Some(parts) = event
            .get_mut("content")
            .and_then(|c| c.get_mut("parts"))
            .and_then(serde_json::Value::as_array_mut)
        else {
            return;
        };
        let mut rem_text = streamed.text.as_str();
        let mut rem_thought = streamed.thought.as_str();
        let taken = std::mem::take(parts);
        let mut deduped = Vec::with_capacity(taken.len());
        for mut part in taken {
            if let Some(s) = part
                .get("text")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
            {
                let is_thought =
                    part.get("thought").and_then(serde_json::Value::as_bool) == Some(true);
                let rem = if is_thought {
                    &mut rem_thought
                } else {
                    &mut rem_text
                };
                if rem.is_empty() {
                    deduped.push(part);
                } else if let Some(suffix) = s.strip_prefix(*rem) {
                    *rem = "";
                    if !suffix.is_empty() {
                        if let Some(obj) = part.as_object_mut() {
                            obj.insert(
                                "text".to_string(),
                                serde_json::Value::String(suffix.to_string()),
                            );
                        }
                        deduped.push(part);
                    }
                } else if let Some(rest) = rem.strip_prefix(s.as_str()) {
                    *rem = rest;
                } else {
                    // Fallback when normalization slightly altered already-streamed text:
                    // drop rather than repeating the full accumulated reply.
                    *rem = "";
                }
            } else if let Some(pos) = streamed.other_parts.iter().position(|p| p == &part) {
                streamed.other_parts.remove(pos);
            } else {
                deduped.push(part);
            }
        }
        if deduped.is_empty() {
            if let Some(obj) = event.as_object_mut() {
                obj.remove("content");
            }
        } else {
            *parts = deduped;
        }
    }
}

/// Formats one NDJSON line emitted by `adk_server::agent_engine::dispatch_stream`
/// into either a `_StreamingRunResponse` line (for `streaming_agent_run_with_events`)
/// or a Python-ADK `Event` line (for `stream_query` / `async_stream_query`).
async fn format_agent_engine_ndjson_line(
    line: &[u8],
    run_ctx: Option<&StreamRunWithEventsContext>,
    dedup: &mut StreamedEventDedup,
) -> Vec<u8> {
    let trimmed = line
        .strip_suffix(b"\n")
        .unwrap_or(line)
        .strip_suffix(b"\r")
        .unwrap_or(line);
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(mut json_val) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
        return scrub_ndjson_line(line);
    };
    scrub_credentials_from_json(&mut json_val);

    let is_event = json_val.as_object().is_some_and(|m| {
        m.contains_key("author") || m.contains_key("invocation_id") || m.contains_key("actions")
    });
    let artifact_delta: Vec<(String, i64)> = if is_event && run_ctx.is_some() {
        json_val
            .get("actions")
            .and_then(|a| a.get("artifact_delta").or_else(|| a.get("artifactDelta")))
            .and_then(serde_json::Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_i64().map(|ver| (k.clone(), ver)))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if is_event {
        event_to_python_adk_json(&mut json_val);
        if !dedup.process_event(&mut json_val) {
            return Vec::new();
        }
    }

    if let Some(ctx) = run_ctx {
        if !is_event {
            // Convert mid-stream problem-JSON error into a valid _StreamingRunResponse error event.
            let detail = json_val
                .get("detail")
                .or_else(|| json_val.get("error"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Agent execution error")
                .to_string();
            let code = json_val
                .get("code")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("INTERNAL_ERROR")
                .to_string();
            let now_secs = chrono::Utc::now().timestamp_micros() as f64 / 1_000_000.0;
            let wrapped = serde_json::json!({
                "events": [{
                    "id": uuid::Uuid::new_v4().to_string(),
                    "invocation_id": "",
                    "author": APP_NAME,
                    "timestamp": now_secs,
                    "error_code": code,
                    "error_message": detail,
                    "content": {
                        "role": "model",
                        "parts": [{"text": detail}],
                    },
                    "turn_complete": true,
                    "actions": {
                        "state_delta": {},
                        "artifact_delta": {},
                        "requested_auth_configs": {},
                        "requested_tool_confirmations": {},
                    }
                }],
                "session_id": ctx.session_id,
            });
            if let Ok(mut out) = serde_json::to_vec(&wrapped) {
                out.push(b'\n');
                return out;
            }
            return scrub_ndjson_line(line);
        }

        let mut artifacts_out = Vec::new();
        for (file_name, version) in artifact_delta {
            if let Ok(loaded) = ctx
                .artifacts
                .load(LoadRequest {
                    app_name: APP_NAME.to_string(),
                    user_id: ctx.user_id.clone(),
                    session_id: ctx.session_id.clone(),
                    file_name: file_name.clone(),
                    version: Some(version),
                })
                .await
                && let Ok(raw_part) = serde_json::to_value(&loaded.part)
            {
                let part_json = adk_part_to_genai_json(&raw_part);
                artifacts_out.push(serde_json::json!({
                    "file_name": file_name,
                    "versions": [{
                        "version": version,
                        "data": part_json,
                    }],
                }));
            }
        }

        let mut resp = serde_json::Map::new();
        resp.insert("events".to_string(), serde_json::json!([json_val]));
        if !artifacts_out.is_empty() {
            resp.insert(
                "artifacts".to_string(),
                serde_json::Value::Array(artifacts_out),
            );
        }
        if !ctx.session_id.is_empty() {
            resp.insert(
                "session_id".to_string(),
                serde_json::Value::String(ctx.session_id.clone()),
            );
        }
        if let Ok(mut out) = serde_json::to_vec(&serde_json::Value::Object(resp)) {
            out.push(b'\n');
            return out;
        }
        return scrub_ndjson_line(line);
    }

    if let Ok(mut out) = serde_json::to_vec(&json_val) {
        out.push(b'\n');
        return out;
    }
    scrub_ndjson_line(line)
}

/// Re-streams an Agent Engine NDJSON response, converting each event line into
/// the Python `google-adk` schema (and wrapping `streaming_agent_run_with_events`
/// lines in `_StreamingRunResponse`).
fn transform_agent_engine_stream_response(
    response: Response,
    run_ctx: Option<StreamRunWithEventsContext>,
) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let upstream = body.into_data_stream();
    let stream = futures::stream::unfold(
        (
            upstream,
            Vec::<u8>::new(),
            run_ctx,
            StreamedEventDedup::default(),
            false,
        ),
        |(mut upstream, mut buf, run_ctx, mut dedup, done)| async move {
            if done {
                return None;
            }
            loop {
                if let Some(at) = memchr::memchr(b'\n', &buf) {
                    let line: Vec<u8> = buf.drain(..=at).collect();
                    let formatted =
                        format_agent_engine_ndjson_line(&line, run_ctx.as_ref(), &mut dedup).await;
                    if !formatted.is_empty() {
                        return Some((
                            Ok::<_, axum::Error>(Bytes::from(formatted)),
                            (upstream, buf, run_ctx, dedup, false),
                        ));
                    }
                    continue;
                }
                if buf.len() > MAX_SCRUBBED_SSE_EVENT_BYTES {
                    buf.clear();
                    return Some((
                        Err(axum::Error::new(
                            "NDJSON event line too large to process; stream aborted",
                        )),
                        (upstream, buf, run_ctx, dedup, true),
                    ));
                }
                match upstream.next().await {
                    Some(Ok(chunk)) => {
                        buf.extend_from_slice(&chunk);
                    }
                    Some(Err(e)) => {
                        return Some((Err(e), (upstream, buf, run_ctx, dedup, true)));
                    }
                    None => {
                        let tail = if buf.is_empty() {
                            Vec::new()
                        } else {
                            let rem = std::mem::take(&mut buf);
                            format_agent_engine_ndjson_line(&rem, run_ctx.as_ref(), &mut dedup)
                                .await
                        };
                        if let Some(ref ctx) = run_ctx
                            && ctx.ephemeral_session
                        {
                            let _ = ctx
                                .sessions
                                .delete(adk_rust::session::DeleteRequest {
                                    app_name: APP_NAME.to_string(),
                                    user_id: ctx.user_id.clone(),
                                    session_id: ctx.session_id.clone(),
                                })
                                .await;
                        }
                        if tail.is_empty() {
                            return None;
                        }
                        return Some((
                            Ok(Bytes::from(tail)),
                            (upstream, buf, run_ctx, dedup, true),
                        ));
                    }
                }
            }
        },
    )
    .fuse();
    Response::from_parts(parts, Body::from_stream(stream))
}

/// Converts any `events` arrays inside a unary `/api/reasoning_engine` response
/// (`get_session`, `create_session`, `list_sessions`) into Python `google-adk` format.
async fn transform_agent_engine_unary_response(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_SCRUBBED_JSON_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(mut json_val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    scrub_credentials_from_json(&mut json_val);
    if let Some(output) = json_val
        .get_mut("output")
        .and_then(serde_json::Value::as_object_mut)
    {
        if let Some(events) = output
            .get_mut("events")
            .and_then(serde_json::Value::as_array_mut)
        {
            for ev in events.iter_mut() {
                event_to_python_adk_json(ev);
            }
        }
        if let Some(sessions) = output
            .get_mut("sessions")
            .and_then(serde_json::Value::as_array_mut)
        {
            for sess in sessions.iter_mut() {
                if let Some(events) = sess
                    .get_mut("events")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    for ev in events.iter_mut() {
                        event_to_python_adk_json(ev);
                    }
                }
            }
        }
    }
    if let Ok(cleaned) = serde_json::to_vec(&json_val) {
        parts.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(parts, Body::from(cleaned));
    }
    Response::from_parts(parts, Body::from(bytes))
}

/// Normalizes incoming Agent Engine requests and outgoing responses so:
/// 1. Requests forwarded by the Vertex AI ReasoningEngine proxy without a
///    `Content-Type: application/json` header are still accepted by `axum::Json`.
/// 2. Both `class_method` and `classMethod` envelope keys are accepted.
/// 3. Gemini Enterprise's `streaming_agent_run_with_events` (`_StreamRunRequest`
///    carrying `message`, `authorizations`, `events`, `artifacts`, and optional
///    `user_id`/`session_id`) is translated into `AgentRunRequest` on input and
///    wrapped in `_StreamingRunResponse` (`{"events": [...], "artifacts": [...], "session_id": "..."}`)
///    on output.
/// 4. `temp:<AUTH_ID>` tokens and `stream_query` state deltas are preserved
///    across session persistence while scrubbed from all outgoing responses.
async fn normalize_agent_engine_request(
    State((sessions, artifacts)): State<(Arc<dyn SessionService>, Arc<dyn ArtifactService>)>,
    req: Request,
    next: Next,
) -> Response {
    let is_stream_path = req.uri().path() == "/api/stream_reasoning_engine";
    let (mut parts, body) = req.into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    parts.headers.remove(header::ACCEPT_ENCODING);
    let Ok(bytes) = to_bytes(body, 16 * 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(mut payload) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        parts.headers.remove(header::CONTENT_LENGTH);
        return next
            .run(Request::from_parts(parts, Body::from(bytes)))
            .await;
    };
    let mut mutated = false;
    if let Some(obj) = payload.as_object_mut()
        && !obj.contains_key("class_method")
        && let Some(camel) = obj.remove("classMethod")
    {
        obj.insert("class_method".to_string(), camel);
        mutated = true;
    }
    let class_method = payload
        .get("class_method")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut stream_run_ctx: Option<StreamRunWithEventsContext> = None;

    if let Some(input) = payload.get_mut("input").and_then(|v| v.as_object_mut()) {
        if class_method == "async_add_session_to_memory"
            && (!input.contains_key("user_id") || !input.contains_key("session_id"))
            && let Some(session_obj) = input.get("session").and_then(|v| v.as_object())
        {
            let uid = session_obj
                .get("user_id")
                .or_else(|| session_obj.get("userId"))
                .cloned();
            let sid = session_obj.get("id").cloned();
            if let Some(uid) = uid {
                input.entry("user_id".to_string()).or_insert(uid);
                mutated = true;
            }
            if let Some(sid) = sid {
                input.entry("session_id".to_string()).or_insert(sid);
                mutated = true;
            }
        }
        if let Some(state_obj) = input.get_mut("state").and_then(|v| v.as_object_mut())
            && copy_temp_state_keys(state_obj)
        {
            mutated = true;
        }
        if matches!(class_method.as_str(), "stream_query" | "async_stream_query") {
            if !input.contains_key("user_id") {
                let uid = input
                    .get("userId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default_user")
                    .to_string();
                input.insert("user_id".to_string(), serde_json::Value::String(uid));
                mutated = true;
            }
            if let Some(msg) = input.get("message").cloned()
                && msg.is_object()
            {
                input.insert("message".to_string(), normalize_agent_engine_content(msg));
                mutated = true;
            }
            if input.contains_key("state_delta")
                || input.contains_key("stateDelta")
                || input.contains_key("state")
                || input.contains_key("authorizations")
            {
                apply_stream_query_state_delta(sessions.as_ref(), input).await;
                mutated = true;
            }
        }
        if class_method == "streaming_agent_run_with_events" {
            let parsed_inner = match input.get("request_json") {
                Some(serde_json::Value::String(raw_req)) => {
                    serde_json::from_str::<serde_json::Value>(raw_req).ok()
                }
                Some(serde_json::Value::Object(map)) => {
                    Some(serde_json::Value::Object(map.clone()))
                }
                _ => None,
            };
            if let Some(mut inner) = parsed_inner
                && let Some(inner_obj) = inner.as_object_mut()
            {
                let user_id = inner_obj
                    .get("user_id")
                    .or_else(|| inner_obj.get("userId"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default_user")
                    .to_string();
                inner_obj.insert(
                    "user_id".to_string(),
                    serde_json::Value::String(user_id.clone()),
                );

                let raw_session_id = inner_obj
                    .get("session_id")
                    .or_else(|| inner_obj.get("sessionId"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let ephemeral_session = raw_session_id.is_none();
                let session_id = raw_session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                inner_obj.insert(
                    "session_id".to_string(),
                    serde_json::Value::String(session_id.clone()),
                );

                if let Some(raw_msg) = inner_obj
                    .get("new_message")
                    .or_else(|| inner_obj.get("newMessage"))
                    .or_else(|| inner_obj.get("message"))
                    .cloned()
                {
                    let normalized_msg = normalize_agent_engine_content(raw_msg);
                    inner_obj.insert("new_message".to_string(), normalized_msg);
                }

                let mut delta_map = serde_json::Map::new();
                for field in ["state", "state_delta", "stateDelta"] {
                    if let Some(serde_json::Value::Object(mut obj)) = inner_obj.remove(field) {
                        copy_temp_state_keys(&mut obj);
                        for (k, v) in obj {
                            delta_map.insert(k, v);
                        }
                    }
                }
                let mut has_authorizations = false;
                if let Some(auths) = inner_obj
                    .get("authorizations")
                    .and_then(serde_json::Value::as_object)
                {
                    has_authorizations = extract_authorizations_into_delta(auths, &mut delta_map);
                }
                copy_temp_state_keys(&mut delta_map);
                if !delta_map.is_empty() {
                    inner_obj.insert(
                        "state_delta".to_string(),
                        serde_json::Value::Object(delta_map.clone()),
                    );
                }

                // Initialize session with historical events if the session does not yet exist.
                let history_events = inner_obj
                    .get("events")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if !history_events.is_empty() {
                    let exists = sessions
                        .get(adk_rust::session::GetRequest {
                            app_name: APP_NAME.to_string(),
                            user_id: user_id.clone(),
                            session_id: session_id.clone(),
                            num_recent_events: Some(1),
                            after: None,
                        })
                        .await
                        .is_ok();
                    if !exists {
                        let mut initial_state: HashMap<String, serde_json::Value> = delta_map
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        initial_state.insert(
                            "agent_engine:upstream_session_id".to_string(),
                            serde_json::Value::String(session_id.clone()),
                        );
                        if sessions
                            .create(adk_rust::session::CreateRequest {
                                app_name: APP_NAME.to_string(),
                                user_id: user_id.clone(),
                                session_id: Some(session_id.clone()),
                                state: initial_state,
                            })
                            .await
                            .is_ok()
                            && let (Ok(app_name), Ok(uid), Ok(sid)) = (
                                adk_rust::AppName::try_from(APP_NAME),
                                adk_rust::UserId::try_from(user_id.as_str()),
                                adk_rust::SessionId::try_from(session_id.as_str()),
                            )
                        {
                            for raw_ev in &history_events {
                                if let Some(ev) = parse_historical_event(raw_ev) {
                                    let _ = sessions
                                        .append_event_for_identity(
                                            adk_rust::session::AppendEventRequest {
                                                identity: adk_rust::AdkIdentity {
                                                    app_name: app_name.clone(),
                                                    user_id: uid.clone(),
                                                    session_id: sid.clone(),
                                                },
                                                event: ev,
                                            },
                                        )
                                        .await;
                                }
                            }
                        }
                    }
                }

                if let Some(req_artifacts) = inner_obj
                    .get("artifacts")
                    .and_then(serde_json::Value::as_array)
                    .filter(|a| !a.is_empty())
                {
                    save_request_artifacts(
                        artifacts.as_ref(),
                        &user_id,
                        &session_id,
                        req_artifacts,
                    )
                    .await;
                }

                tracing::info!(
                    class_method = %class_method,
                    user_id = %user_id,
                    session_id = %session_id,
                    ephemeral_session = ephemeral_session,
                    has_authorizations = has_authorizations,
                    history_events = history_events.len(),
                    "normalized streaming_agent_run_with_events request"
                );

                stream_run_ctx = Some(StreamRunWithEventsContext {
                    user_id,
                    session_id,
                    ephemeral_session,
                    sessions: sessions.clone(),
                    artifacts: artifacts.clone(),
                });

                if let Ok(updated) = serde_json::to_string(&inner) {
                    input.insert(
                        "request_json".to_string(),
                        serde_json::Value::String(updated),
                    );
                    mutated = true;
                }
            }
        }
    }
    let body_bytes = if mutated {
        Bytes::from(serde_json::to_vec(&payload).unwrap_or_else(|_| bytes.to_vec()))
    } else {
        bytes
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    let response = next
        .run(Request::from_parts(parts, Body::from(body_bytes)))
        .await;
    if !response.status().is_success() {
        return response;
    }
    if is_stream_path {
        transform_agent_engine_stream_response(response, stream_run_ctx)
    } else {
        transform_agent_engine_unary_response(response).await
    }
}

/// Builds the Vertex AI Agent Engine (ReasoningEngine BYOC) dispatch router
/// (`POST /api/reasoning_engine`, `POST /api/stream_reasoning_engine`).
///
/// # Errors
///
/// Returns an error when the underlying runner cannot be constructed.
pub fn build_agent_engine_router(runtime: &AgentRuntime) -> anyhow::Result<Router> {
    let runner = runtime.build_runner(DEFAULT_USER_ID)?;
    let state = adk_rust::server::AgentEngineState::new(runner)
        .with_memory_service(runtime.memory_service.clone())
        .with_artifact_service(runtime.artifact_service.clone());
    Ok(
        adk_rust::server::agent_engine_router(state).layer(middleware::from_fn_with_state(
            (
                runtime.session_service.clone(),
                runtime.artifact_service.clone(),
            ),
            normalize_agent_engine_request,
        )),
    )
}

/// Assembles the HTTP application: `adk-server` REST/A2A/AG-UI routes
/// (authenticated through [`CookieIdentityExtractor`]), the `adk-surface` API
/// and `/ui/` web home, OAuth / studio routes (`/app/`), [`guard_adk_routes`],
/// and HTTP response compression.
///
/// # Errors
///
/// Returns an error when the `adk-surface` engine or runner cannot be built.
pub fn build_app(config: ServerConfig, routes: OAuthRoutes) -> anyhow::Result<Router> {
    build_app_with_services(config, routes, None, None)
}

/// Like [`build_app`], optionally merging the Agent Engine BYOC dispatch router.
///
/// # Errors
///
/// Returns an error when the `adk-surface` engine or runner cannot be built.
pub fn build_app_with_agent_engine(
    config: ServerConfig,
    routes: OAuthRoutes,
    agent_engine: Option<Router>,
) -> anyhow::Result<Router> {
    build_app_with_services(config, routes, agent_engine, None)
}

/// Like [`build_app_with_agent_engine`], optionally supplying a shared
/// [`ApprovalService`] so `/api/approvals`, `/ui/`, and the agent runtime use
/// the same approval inbox and decision store.
///
/// # Errors
///
/// Returns an error when the `adk-surface` engine or runner cannot be built.
pub fn build_app_with_services(
    config: ServerConfig,
    routes: OAuthRoutes,
    agent_engine: Option<Router>,
    approval_service: Option<Arc<dyn ApprovalService>>,
) -> anyhow::Result<Router> {
    let credentials = routes.credentials.clone();
    let admins = routes.admins.clone();
    let governance = GovernanceControl::new();
    let approvals = approval_service.unwrap_or_else(crate::agent::build_approval_service);
    let config = config
        .with_governance(governance.clone())
        .with_request_context(Arc::new(
            CookieIdentityExtractor::new(credentials.clone()).with_admins(admins.clone()),
        ));

    let root_agent = config.agent_loader.root_agent();
    let mut runner_builder = Runner::builder()
        .app_name(APP_NAME)
        .agent(root_agent)
        .session_service(config.session_service.clone())
        .governance(governance)
        .run_config(
            RunConfig::builder()
                .approval_service(approvals.clone())
                .build(),
        );
    if let Some(artifacts) = &config.artifact_service {
        runner_builder = runner_builder.artifact_service(artifacts.clone());
    }
    if let Some(memory) = &config.memory_service {
        runner_builder = runner_builder.memory_service(memory.clone());
    }
    if let Some(compaction) = &config.compaction_config {
        runner_builder = runner_builder.compaction_config(compaction.clone());
    }
    if let (Some(cache_cfg), Some(cache)) = (&config.context_cache_config, &config.cache_capable) {
        runner_builder = runner_builder
            .context_cache_config(cache_cfg.clone())
            .cache_capable(cache.clone());
    }
    let surface_runner = Arc::new(runner_builder.build()?);
    let mut source_builder = LocalSource::builder(APP_NAME)
        .sessions(config.session_service.clone())
        .approvals(approvals.clone())
        .runner(surface_runner);
    if let Some(artifacts) = &config.artifact_service {
        source_builder = source_builder.artifacts(artifacts.clone());
    }
    let source = source_builder.build()?;
    let engine = adk_ui::catalogs::register(SurfaceEngine::builder(Arc::new(source)))
        .places([Place::web()])
        .stops_need("operator")
        .grant(GrantedUse::new(
            "genui",
            adk_surface::words::SHOW_FORMS_AND_TABLES,
        ))
        .build();

    let mut app = ServerBuilder::new(config)
        .with_approval_service(approvals)
        .with_ag_ui_extension(Arc::new(adk_ui::catalogs::ag_ui()))
        .add_api_routes(adk_surface::web::router(engine.clone()))
        .add_api_routes(adk_surface::web::genui::router_wired(
            engine,
            GenuiWiring {
                ag_ui: true,
                mcp_apps: false,
            },
        ))
        .add_root_routes(ui_home_routes())
        .build()
        .merge(oauth_router(routes));
    if let Some(ae_router) = agent_engine {
        app = app.merge(ae_router);
    }
    let app = app
        .layer(middleware::from_fn(serve_marketing_root))
        .layer(middleware::from_fn_with_state(
            (credentials, admins),
            guard_adk_routes,
        ))
        .layer(tower_http::compression::CompressionLayer::new().compress_when(compressible()));
    Ok(app)
}

/// How long in-flight requests may finish after SIGTERM (`SHUTDOWN_GRACE_SECS`).
fn shutdown_grace_period() -> Duration {
    std::env::var("SHUTDOWN_GRACE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_SHUTDOWN_GRACE, Duration::from_secs)
}

/// Serves the agent (web UI at `/ui/`, REST API under `/api`, OAuth callback,
/// and — when [`is_agent_engine_enabled`] is true — the Agent Engine BYOC
/// dispatch routes `/api/reasoning_engine` and `/api/stream_reasoning_engine`).
///
/// # Errors
///
/// Returns an error when the listener cannot be bound or the server fails.
pub async fn serve(runtime: AgentRuntime, host: &str, port: u16) -> anyhow::Result<()> {
    serve_with_mode(runtime, host, port, is_agent_engine_enabled()).await
}

/// Serves the agent in Agent Engine BYOC mode (`/api/reasoning_engine` and
/// `/api/stream_reasoning_engine` enabled).
///
/// # Errors
///
/// Returns an error when the listener cannot be bound or the server fails.
pub async fn serve_agent_engine(
    runtime: AgentRuntime,
    host: &str,
    port: u16,
) -> anyhow::Result<()> {
    serve_with_mode(runtime, host, port, true).await
}

async fn serve_with_mode(
    runtime: AgentRuntime,
    host: &str,
    port: u16,
    agent_engine: bool,
) -> anyhow::Result<()> {
    if !agent_engine {
        runtime
            .credentials
            .enable_interactive_wait(Duration::from_secs(300), true);
    }
    runtime
        .credentials
        .attach_session_service(runtime.session_service.clone());
    let ae_router = if agent_engine {
        Some(build_agent_engine_router(&runtime)?)
    } else {
        None
    };
    let app = build_app_with_services(
        server_config(&runtime),
        runtime.oauth_routes(true),
        ae_router,
        Some(runtime.approval_service.clone()),
    )?;
    let listener = tokio::net::TcpListener::bind((host, port)).await?;
    if agent_engine {
        tracing::info!(
            "AdSpace Agent (Agent Engine BYOC) listening on http://{host}:{port}  (/api/reasoning_engine, /api/stream_reasoning_engine, /health)"
        );
    } else if runtime.credentials.flow().config().is_configured() {
        tracing::info!(
            "AdSpace Agent listening on http://{host}:{port}  (studio: http://{host}:{port}/app/  ·  Google Sign-In required; /ui/ admin-only)"
        );
    } else {
        tracing::info!(
            "AdSpace Agent listening on http://{host}:{port}  (studio: http://{host}:{port}/app/  ·  dev UI: http://{host}:{port}/ui/)"
        );
        tracing::warn!(
            "CLIENT_ID / CLIENT_SECRET are not set: the API and /ui/ are open to anyone who can reach this port as the anonymous user"
        );
    }
    runtime.log_redirect_uri();

    let credentials = runtime.credentials.clone();
    let mut graceful_rx = credentials.subscribe_shutdown();
    let mut force_rx = credentials.subscribe_shutdown();
    tokio::spawn(async move {
        shutdown_signal().await;
        credentials.notify_shutdown();
    });

    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = graceful_rx.wait_for(|&v| v).await;
    });

    // Let in-flight turns finish, but never outlive the platform's grace
    // period (Cloud Run sends SIGKILL 10 s after SIGTERM).
    let grace = shutdown_grace_period();
    tokio::select! {
        res = server => res?,
        _ = async move {
            let _ = force_rx.wait_for(|&v| v).await;
            tokio::time::sleep(grace).await;
            tracing::warn!("Shutdown grace period ({grace:?}) elapsed; aborting in-flight requests");
        } => {}
    }
    Ok(())
}

/// Runs the interactive console REPL (adk-cli's launcher: readline history,
/// streaming output, think-block rendering). The session belongs to user
/// [`DEFAULT_USER_ID`]; adk-cli does not expose a user-id setting.
///
/// The OAuth redirect handler is served on `host:port` in the background so
/// Google authorizations started from the console can complete into the
/// console's session.
///
/// # Errors
///
/// Returns an error when the REPL cannot start or a turn fails.
pub async fn console(runtime: AgentRuntime, host: &str, port: u16) -> anyhow::Result<()> {
    match tokio::net::TcpListener::bind((host, port)).await {
        Ok(listener) => {
            tracing::info!("OAuth callback listening on http://{host}:{port}{OAUTH_CALLBACK_PATH}");
            runtime.log_redirect_uri();
            // No automatic resume here: the REPL only prints its own turns.
            tokio::spawn(
                axum::serve(listener, oauth_router(runtime.oauth_routes(false))).into_future(),
            );
        }
        Err(e) => tracing::warn!(
            "Cannot bind {host}:{port} for the OAuth callback ({e}); Google authorizations will not complete in this console"
        ),
    }
    launcher(&runtime).run_console_directly().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_config_from_env_allows_loopback_and_configured_hosts() {
        let cfg = security_config_from(None, None, None, false);
        assert!(cfg.allows_host("127.0.0.1:8000"));
        assert!(cfg.allows_host("localhost:8000"));
        assert!(!cfg.allows_host("evil.example"));

        let cloud_run = security_config_from(
            Some("custom.example.com,  app.internal:8443 "),
            Some("https://custom.example.com, https://app.internal:8443"),
            Some("https://studio.example.net/app/"),
            true,
        );
        assert!(cloud_run.allows_host("custom.example.com"));
        assert!(cloud_run.allows_host("app.internal:8443"));
        assert!(cloud_run.allows_host("studio.example.net"));
        assert!(cloud_run.allows_host("adspace-agent-123.us-central1.run.app"));
        assert!(!cloud_run.allows_host("evil.example"));
        assert_eq!(
            cloud_run.allowed_origins,
            vec!["https://custom.example.com", "https://app.internal:8443"]
        );

        let dedup_wildcard = security_config_from(Some("*, .run.app"), None, None, true);
        assert_eq!(dedup_wildcard.allowed_hosts, vec!["*", ".run.app"]);
    }

    #[test]
    fn callback_script_reports_to_the_opener_and_closes_only_on_success() {
        let ok = callback_script("ok");
        assert!(ok.contains("new BroadcastChannel(\"adspace:oauth\").postMessage"));
        assert!(ok.contains("window.opener.postMessage"));
        assert!(ok.contains("status:\"ok\""));
        assert!(ok.contains("window.close()"));
        let error = callback_script("error");
        assert!(error.contains("status:\"error\""));
        assert!(!error.contains("window.close()"));
    }

    #[tokio::test]
    async fn middleware_serves_marketing_root_and_preserves_ui_html() {
        use axum::routing::get;
        use tower::ServiceExt as _;

        let app = Router::new()
            .route(
                "/ui/",
                get(|| async { Html("<html><body><div id=\"root\"></div></body></html>") }),
            )
            .route(
                "/ui/assets/app.js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/javascript")],
                        "console.log(1)",
                    )
                }),
            )
            .layer(middleware::from_fn(serve_marketing_root));

        let root = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(root.status(), StatusCode::OK);
        assert_eq!(
            root.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let root_body = String::from_utf8(
            to_bytes(root.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(root_body.contains("AdSpace Agent"));
        assert!(root_body.contains("href=\"/app/\""));
        assert!(!root_body.contains("Tony") && !root_body.contains("Coconate"));

        let head_root = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(axum::http::Method::HEAD)
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(head_root.status(), StatusCode::OK);
        assert_eq!(
            head_root.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert!(
            to_bytes(head_root.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );

        let ui = app
            .clone()
            .oneshot(Request::builder().uri("/ui/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ui.status(), StatusCode::OK);
        let ui_body =
            String::from_utf8(to_bytes(ui.into_body(), usize::MAX).await.unwrap().to_vec())
                .unwrap();
        assert_eq!(ui_body, "<html><body><div id=\"root\"></div></body></html>");
    }

    #[tokio::test]
    async fn studio_routes_and_user_cookie_authentication_work() {
        use adk_rust::session::InMemorySessionService;
        use tower::ServiceExt as _;

        let flow = crate::auth::GoogleOAuthFlow::new(crate::auth::OAuthClientConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            redirect_uri: "http://localhost:8000/oauth2/callback".into(),
        });
        let credentials = Arc::new(SessionCredentialManager::new(flow));
        let routes = OAuthRoutes {
            credentials: credentials.clone(),
            sessions: Arc::new(InMemorySessionService::new()),
            resume: None,
            admins: AdminAllowList::new(["Nate@example.com".to_string()]),
        };
        let app = oauth_router(routes);

        // 1. `/app/` serves the studio shell.
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/app/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let html = String::from_utf8(
            to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("AdSpace"));
        assert!(html.contains("/app/app.js"));

        // 1a. The studio client is served as ES modules under `/app/<path>`;
        // the two stylesheets keep their own routes and unknown paths are 404.
        for path in [
            "/app/app.js",
            "/app/state.js",
            "/app/adk-ui/a2ui.js",
            "/app/adk-ui/charts.js",
        ] {
            let js = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(js.status(), StatusCode::OK, "{path}");
            assert_eq!(
                js.headers()[header::CONTENT_TYPE],
                "application/javascript; charset=utf-8"
            );
            assert_eq!(js.headers()[header::CACHE_CONTROL], "no-cache");
        }
        for path in ["/app/app.css", "/app/adk-ui.css"] {
            let css = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(css.status(), StatusCode::OK, "{path}");
            assert_eq!(
                css.headers()[header::CONTENT_TYPE],
                "text/css; charset=utf-8"
            );
        }
        // The studio links both stylesheets.
        assert!(html.contains("/app/adk-ui.css") && html.contains("/app/app.css"));
        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/app/nope.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // 1b. `/favicon.ico` and `/favicon.svg` return 200 OK with the SVG icon.
        for path in ["/favicon.ico", "/favicon.svg"] {
            let fav = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(fav.status(), StatusCode::OK);
            assert_eq!(
                fav.headers()[header::CONTENT_TYPE],
                "image/svg+xml; charset=utf-8"
            );
            let body = to_bytes(fav.into_body(), usize::MAX).await.unwrap();
            assert_eq!(body.as_ref(), STUDIO_FAVICON_SVG.as_bytes());
        }

        // 1b-2. Marketing showcase assets are publicly served at root paths.
        for (path, expected_ct) in [
            ("/index.html", "text/html; charset=utf-8"),
            ("/pitch-deck.html", "text/html; charset=utf-8"),
            ("/showcase.css", "text/css; charset=utf-8"),
            ("/marketing.css", "text/css; charset=utf-8"),
            ("/marketing.js", "application/javascript; charset=utf-8"),
            ("/deck.css", "text/css; charset=utf-8"),
            ("/deck.js", "application/javascript; charset=utf-8"),
        ] {
            let asset = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(asset.status(), StatusCode::OK, "{path}");
            assert_eq!(asset.headers()[header::CONTENT_TYPE], expected_ct, "{path}");
            if path == "/pitch-deck.html" {
                let deck_body = String::from_utf8(
                    to_bytes(asset.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .to_vec(),
                )
                .unwrap();
                assert!(!deck_body.contains("Tony") && !deck_body.contains("Coconate"));
            }
        }

        // Clean pitch-deck aliases redirect to `/pitch-deck.html` so relative
        // stylesheet/script/logo paths resolve cleanly.
        for alias in ["/pitch-deck", "/pitch-deck/", "/deck", "/deck/"] {
            let redir = app
                .clone()
                .oneshot(Request::builder().uri(alias).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(redir.status(), StatusCode::SEE_OTHER, "{alias}");
            assert_eq!(
                redir.headers()[header::LOCATION],
                "/pitch-deck.html",
                "{alias}"
            );
        }

        // 1c. The liveness check answers without a cookie.
        let alive = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(HEALTHCHECK_PATH)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alive.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(alive.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            b"ok"
        );

        // 2. `/auth/me` is unauthenticated without a cookie.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/me")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["authenticated"], false);

        // 3. `/auth/me` returns the signed-in Google user when a valid cookie is present.
        let user = AuthenticatedUser {
            id: "nate@example.com".into(),
            email: "nate@example.com".into(),
            name: "Nate".into(),
            picture: Some("https://example.com/avatar.png".into()),
            sub: Some("1234567890".into()),
            iat: chrono::Utc::now().timestamp(),
        };
        let cookie_val = credentials.sign_user_cookie(&user);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/me")
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={cookie_val}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["authenticated"], true);
        assert_eq!(body["user"]["email"], "nate@example.com");
        assert_eq!(body["is_admin"], true);
        assert!(body["models"]["pricing"].is_object());

        // 4. `/oauth2/callback` escapes reflected query error strings.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/oauth2/callback?error=%3Cscript%3Ealert(1)%3C/script%3E")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let err_html = String::from_utf8(
            to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!err_html.contains("<script>alert(1)</script>"));
        assert!(err_html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

        // 5. `guard_adk_routes` blocks unauthenticated user API calls and scrubs
        // both credential keys from session responses.
        let api_app = Router::new()
            .route(
                "/api/apps/{app}/users/{user_id}/sessions",
                get(|| async {
                    Json(serde_json::json!([{
                        "id": "s1",
                        "state": {
                            CREDENTIALS_STATE_KEY: { "access_token": "secret-token" },
                            USER_CREDENTIALS_STATE_KEY: { "access_token": "user-secret-token" },
                            "visible": "ok"
                        }
                    }]))
                }),
            )
            .layer(middleware::from_fn_with_state(
                (credentials.clone(), AdminAllowList::default()),
                guard_adk_routes,
            ));

        let unauth = api_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/apps/adspace_agent/users/nate%40example.com/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let authed = api_app
            .oneshot(
                Request::builder()
                    .uri("/api/apps/adspace_agent/users/nate%40example.com/sessions")
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={cookie_val}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);
        let scrubbed: serde_json::Value =
            serde_json::from_slice(&to_bytes(authed.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(scrubbed[0]["state"].get(CREDENTIALS_STATE_KEY).is_none());
        assert!(
            scrubbed[0]["state"]
                .get(USER_CREDENTIALS_STATE_KEY)
                .is_none()
        );
        assert_eq!(scrubbed[0]["state"]["visible"], "ok");

        // 6. `/auth/models` allows administrators to update agent, image, and video models.
        let unauth_models = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/auth/models")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"model":"gemini-4-argon"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_models.status(), StatusCode::UNAUTHORIZED);

        let update_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/auth/models")
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={cookie_val}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"model":"gemini-4-argon","image_model":"imagen-4.0-generate-001","video_model":"veo-3.1-generate-001"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(update_resp.status(), StatusCode::OK);
        let updated_models: serde_json::Value =
            serde_json::from_slice(&to_bytes(update_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(updated_models["model"], "gemini-4-argon");
        assert_eq!(updated_models["image_model"], "imagen-4.0-generate-001");
        assert_eq!(updated_models["video_model"], "veo-3.1-generate-001");
        assert!(updated_models["pricing"].is_object());

        // 6b. A signed-in user who is not an administrator is refused.
        let other = AuthenticatedUser {
            id: "guest@example.com".into(),
            email: "guest@example.com".into(),
            ..user.clone()
        };
        let other_cookie = credentials.sign_user_cookie(&other);
        let forbidden = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/auth/models")
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={other_cookie}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"model":"gemini-4-argon"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let me = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/me")
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={other_cookie}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let me: serde_json::Value =
            serde_json::from_slice(&to_bytes(me.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(me["is_admin"], false);

        // 7. `/oauth2/events` requires the user cookie, then closes immediately
        // on `notify_shutdown()`.
        let anonymous = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(AUTH_EVENTS_PATH)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(AUTH_EVENTS_PATH)
                    .header(header::COOKIE, format!("{USER_COOKIE_NAME}={cookie_val}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        credentials.notify_shutdown();
        let bytes = tokio::time::timeout(
            Duration::from_millis(200),
            to_bytes(resp.into_body(), usize::MAX),
        )
        .await
        .expect("SSE stream must close immediately on shutdown")
        .unwrap();
        assert!(bytes.is_empty());
    }

    fn test_credentials(configured: bool) -> Arc<SessionCredentialManager> {
        let flow = crate::auth::GoogleOAuthFlow::new(crate::auth::OAuthClientConfig {
            client_id: if configured {
                "cid".into()
            } else {
                String::new()
            },
            client_secret: if configured {
                "secret".into()
            } else {
                String::new()
            },
            redirect_uri: "https://agent.example.com/oauth2/callback".into(),
        });
        Arc::new(SessionCredentialManager::new(flow))
    }

    fn signed_cookie(credentials: &SessionCredentialManager, email: &str) -> String {
        let user = AuthenticatedUser {
            id: email.into(),
            email: email.into(),
            name: "Test".into(),
            picture: None,
            sub: None,
            iat: chrono::Utc::now().timestamp(),
        };
        format!("{USER_COOKIE_NAME}={}", credentials.sign_user_cookie(&user))
    }

    #[test]
    fn user_scoped_api_paths_are_recognised() {
        for (path, expected) in [
            ("/api/apps/a/users/u%40x.com/sessions", Some("u@x.com")),
            ("/api/apps/a/users/u/sessions/s", Some("u")),
            ("/api/sessions/a/u/s", Some("u")),
            ("/api/sessions/a/u/s/artifacts/f", Some("u")),
            ("/api/run/a/u/s", Some("u")),
            ("/api/debug/graph/a/u/s/e", Some("u")),
            ("/api/run", None),
            ("/api/run_sse", None),
            ("/api/sessions", None),
            ("/api/apps", None),
            ("/api/apps/a/eval_sets", None),
            ("/auth/me", None),
        ] {
            assert_eq!(
                extract_api_path_user_id(path).as_deref(),
                expected,
                "{path}"
            );
        }
        assert!(carries_session_state("/api/run_sse"));
        assert!(carries_session_state("/api/run"));
        assert!(carries_session_state("/api/run/a/u/s"));
        assert!(carries_session_state("/api/sessions/a/u/s"));
        assert!(carries_session_state("/api/apps/a/users/u/sessions/s"));
        assert!(!carries_session_state("/api/sessions/a/u/s/artifacts/f"));
        assert!(!carries_session_state(
            "/api/surface/decisions/d1/evidence/0"
        ));
        assert!(carries_session_state("/api/surface/sessions/s1/thread"));
        assert!(carries_session_state("/api/surface/sessions/s1/feed"));
        assert!(!carries_session_state("/api/apps"));
        assert!(!carries_session_state("/api/health"));
    }

    #[test]
    fn sse_events_are_scrubbed_frame_by_frame() {
        let event = serde_json::json!({
            "id": "e1",
            "actions": { "stateDelta": {
                CREDENTIALS_STATE_KEY: { "access_token": "ya29.secret", "refresh_token": "1//r" },
                USER_CREDENTIALS_STATE_KEY: { "access_token": "ya29.user-secret" },
                "other": 1
            } }
        });
        let frame = format!("event: message\ndata: {event}\n\n");
        let mut scrubber = SseScrubber::default();
        // Fed in two pieces: nothing is emitted before the frame is complete.
        let (head, tail) = frame.split_at(frame.len() / 2);
        let first = scrubber.push(head.as_bytes()).unwrap();
        assert!(first.is_empty());
        let out = scrubber.push(tail.as_bytes()).unwrap();
        let text = String::from_utf8(out.to_vec()).unwrap();
        assert!(text.starts_with("event: message\ndata: "), "{text}");
        assert!(text.ends_with("\n\n"));
        assert!(!text.contains("ya29.secret"));
        assert!(!text.contains("ya29.user-secret"));
        assert!(!text.contains(CREDENTIALS_STATE_KEY));
        assert!(!text.contains(USER_CREDENTIALS_STATE_KEY));
        assert!(text.contains("\"other\":1"));

        // Keep-alive comments and non-JSON data pass through; a trailing
        // unterminated frame is still scrubbed on finish.
        let out = scrubber
            .push(b": keep-alive\n\ndata: plain text\n\n")
            .unwrap();
        assert_eq!(out.as_ref(), b": keep-alive\n\ndata: plain text\n\n");
        // A frame terminator split across chunks is still detected.
        assert!(scrubber.push(b"data: {\"a\":1}\n").unwrap().is_empty());
        assert_eq!(
            scrubber.push(b"\n").unwrap().as_ref(),
            b"data: {\"a\":1}\n\n"
        );
        let last = format!("data: {event}");
        assert!(scrubber.push(last.as_bytes()).unwrap().is_empty());
        let flushed = String::from_utf8(scrubber.finish().to_vec()).unwrap();
        assert!(!flushed.contains("ya29.secret"));
        assert!(flushed.starts_with("data: {"));
    }

    #[tokio::test]
    async fn api_responses_with_session_state_are_scrubbed_including_sse() {
        use tower::ServiceExt as _;

        let credentials = test_credentials(true);
        let cookie = signed_cookie(&credentials, "nate@example.com");
        let event = serde_json::json!({
            "id": "e1",
            "actions": { "stateDelta": {
                CREDENTIALS_STATE_KEY: { "access_token": "ya29.secret" },
                USER_CREDENTIALS_STATE_KEY: { "access_token": "ya29.secret-user" }
            } }
        });
        let sse_body = format!("data: {event}\n\ndata: {event}\n\n");
        let api_app = Router::new()
            .route(
                "/api/run_sse",
                post(move || {
                    let body = sse_body.clone();
                    async move {
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            Body::from(body),
                        )
                    }
                }),
            )
            .route(
                "/api/sessions/{app}/{user}/{session}",
                get(move || {
                    let event = event.clone();
                    async move { Json(serde_json::json!({ "events": [event] })) }
                }),
            )
            .layer(middleware::from_fn_with_state(
                (credentials.clone(), AdminAllowList::default()),
                guard_adk_routes,
            ));

        let sse = api_app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/run_sse")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sse.status(), StatusCode::OK);
        let text = String::from_utf8(
            to_bytes(sse.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert_eq!(text.matches("data: ").count(), 2, "{text}");
        assert!(!text.contains("ya29.secret"), "{text}");

        let session = api_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/sessions/adspace_agent/nate%40example.com/s1")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(session.status(), StatusCode::OK);
        let json: serde_json::Value =
            serde_json::from_slice(&to_bytes(session.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(
            json["events"][0]["actions"]["stateDelta"]
                .get(CREDENTIALS_STATE_KEY)
                .is_none()
        );
        assert!(
            json["events"][0]["actions"]["stateDelta"]
                .get(USER_CREDENTIALS_STATE_KEY)
                .is_none()
        );
        assert!(!json.to_string().contains("ya29."), "{json}");

        // Path-scoped routes are refused for another user's id.
        let foreign = api_app
            .oneshot(
                Request::builder()
                    .uri("/api/sessions/adspace_agent/victim%40example.com/s1")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn dev_ui_is_hidden_once_sign_in_is_configured() {
        use tower::ServiceExt as _;

        let ui = || {
            Router::new()
                .route("/ui/", get(|| async { Html("<html></html>") }))
                .route("/ui/assets/x.js", get(|| async { "js" }))
                .route("/api/surface/status", get(|| async { "ok" }))
        };
        let credentials = test_credentials(true);
        let admins = AdminAllowList::new(["admin@example.com".to_string()]);
        let configured = ui().layer(middleware::from_fn_with_state(
            (credentials.clone(), admins),
            guard_adk_routes,
        ));
        let resp = configured
            .clone()
            .oneshot(Request::builder().uri("/ui/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()[header::LOCATION], "/app/");
        let resp = configured
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ui/assets/x.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        // Administrators (ADMIN_EMAILS) keep access to the dev UI and its assets.
        let cookie_for = |email: &str| {
            let user = AuthenticatedUser {
                id: "u-1".into(),
                email: email.into(),
                name: "Someone".into(),
                picture: None,
                sub: Some("1".into()),
                iat: chrono::Utc::now().timestamp(),
            };
            format!("{USER_COOKIE_NAME}={}", credentials.sign_user_cookie(&user))
        };
        for (email, status) in [
            ("admin@example.com", StatusCode::OK),
            ("user@example.com", StatusCode::SEE_OTHER),
        ] {
            let resp = configured
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/ui/")
                        .header(header::COOKIE, cookie_for(email))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), status, "{email}");
        }
        let resp = configured
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ui/assets/x.js")
                    .header(header::COOKIE, cookie_for("admin@example.com"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // `/api/surface/*` requires an admin cookie when OAuth is configured.
        let resp = configured
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/surface/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = configured
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/surface/status")
                    .header(header::COOKIE, cookie_for("user@example.com"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let resp = configured
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/surface/status")
                    .header(header::COOKIE, cookie_for("admin@example.com"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let open = ui().layer(middleware::from_fn_with_state(
            (test_credentials(false), AdminAllowList::default()),
            guard_adk_routes,
        ));
        let resp = open
            .oneshot(Request::builder().uri("/ui/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn cookie_identity_extractor_follows_the_sign_in_configuration() {
        let configured = test_credentials(true);
        let admins = AdminAllowList::new(["admin@example.com".to_string()]);
        let extractor = CookieIdentityExtractor::new(configured.clone()).with_admins(admins);
        let anonymous = Request::builder().body(()).unwrap().into_parts().0;
        assert!(matches!(
            extractor.extract(&anonymous).await,
            Err(RequestContextError::MissingAuth)
        ));
        let signed = Request::builder()
            .header(
                header::COOKIE,
                signed_cookie(&configured, "nate@example.com"),
            )
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let context = extractor.extract(&signed).await.unwrap();
        assert_eq!(context.user_id, "nate@example.com");
        assert_eq!(context.metadata["email"], "nate@example.com");
        assert!(context.scopes.is_empty());

        let admin_signed = Request::builder()
            .header(
                header::COOKIE,
                signed_cookie(&configured, "admin@example.com"),
            )
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let admin_ctx = extractor.extract(&admin_signed).await.unwrap();
        assert_eq!(admin_ctx.scopes, vec!["operator"]);

        // Without an OAuth client there is no sign-in: everyone is the default operator user.
        let extractor = CookieIdentityExtractor::new(test_credentials(false));
        let context = extractor.extract(&anonymous).await.unwrap();
        assert_eq!(context.user_id, DEFAULT_USER_ID);
        assert_eq!(context.scopes, vec!["operator"]);
    }

    #[tokio::test]
    async fn login_sets_a_nonce_cookie_and_the_callback_requires_it() {
        use adk_rust::session::InMemorySessionService;
        use tower::ServiceExt as _;

        let credentials = test_credentials(true);
        let app = oauth_router(OAuthRoutes {
            credentials: credentials.clone(),
            sessions: Arc::new(InMemorySessionService::new()),
            resume: None,
            admins: AdminAllowList::default(),
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/login")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_string();
        let set_cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_string();
        assert!(
            set_cookie.starts_with(&format!("{LOGIN_NONCE_COOKIE_NAME}=")),
            "{set_cookie}"
        );
        assert!(
            set_cookie.contains("; Secure"),
            "https base URL: {set_cookie}"
        );
        assert!(set_cookie.contains(&format!("Path={OAUTH_CALLBACK_PATH}")));
        let state = url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.to_string())
            .unwrap();
        let nonce = credentials.login_state_nonce(&state).unwrap();
        assert!(set_cookie.starts_with(&format!("{LOGIN_NONCE_COOKIE_NAME}={nonce};")));

        // The callback refuses a sign-in state from another browser (no / wrong
        // nonce cookie) before it ever contacts Google.
        for cookie in [None, Some(format!("{LOGIN_NONCE_COOKIE_NAME}=other"))] {
            let mut req = Request::builder().uri(format!("/oauth2/callback?code=c&state={state}"));
            if let Some(cookie) = cookie {
                req = req.header(header::COOKIE, cookie);
            }
            let resp = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let html = String::from_utf8(
                to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            assert!(html.contains("not started in this browser"), "{html}");
        }

        // Logging out clears the (Secure) user cookie.
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/auth/logout")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let cleared = resp.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cleared.starts_with(&format!("{USER_COOKIE_NAME}=;")));
        assert!(cleared.contains("Max-Age=0") && cleared.contains("; Secure"));
    }

    #[test]
    fn admin_allow_list_is_case_insensitive_and_ignores_blanks() {
        let admins = AdminAllowList::new([" Admin@Example.com ".to_string(), String::new()]);
        assert!(!admins.is_empty());
        assert!(admins.allows("admin@example.com"));
        assert!(admins.allows("ADMIN@example.com"));
        assert!(!admins.allows("other@example.com"));
        assert!(AdminAllowList::new(Vec::<String>::new()).is_empty());
    }

    #[test]
    fn sse_scrubber_catches_unicode_escaped_credential_keys_and_fast_paths_clean_frames() {
        let mut scrubber = SseScrubber::default();
        // Clean frame preserves exact whitespace formatting via SIMD fast path.
        let clean = b"data: { \"hello\" : \"world\" }\n\n";
        let out = scrubber.push(clean).unwrap();
        assert_eq!(out.as_ref(), clean);

        // Unicode-escaped `"CREDENTIALS_CACHE_KEY"` (`\u0043...`) still triggers
        // full JSON parsing and removes the secret.
        let escaped =
            b"data: {\"state\":{\"\\u0043REDENTIALS_CACHE_KEY\":\"ya29.escaped\",\"ok\":1}}\n\n";
        let scrubbed = String::from_utf8(scrubber.push(escaped).unwrap().to_vec()).unwrap();
        assert!(!scrubbed.contains("ya29.escaped"), "{scrubbed}");
        assert!(scrubbed.contains("\"ok\":1"), "{scrubbed}");
    }

    #[tokio::test]
    async fn studio_static_assets_emit_etag_and_honor_if_none_match() {
        use tower::ServiceExt as _;

        let app = oauth_router(OAuthRoutes {
            credentials: test_credentials(false),
            sessions: Arc::new(adk_rust::session::InMemorySessionService::new()),
            resume: None,
            admins: AdminAllowList::default(),
        });
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/app/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers()[header::ETAG].to_str().unwrap().to_string();
        assert!(etag.starts_with("W/\"") && etag.ends_with('"'));

        let cached = app
            .oneshot(
                Request::builder()
                    .uri("/app/app.js")
                    .header(header::IF_NONE_MATCH, &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        let body = to_bytes(cached.into_body(), usize::MAX).await.unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn agent_engine_dispatch_registers_operations_persists_temp_state_and_scrubs_credentials()
    {
        use adk_rust::artifact::InMemoryArtifactService;
        use adk_rust::session::InMemorySessionService;
        use tower::ServiceExt as _;

        struct EchoAgent;
        #[async_trait]
        impl adk_rust::Agent for EchoAgent {
            fn name(&self) -> &str {
                APP_NAME
            }
            fn description(&self) -> &str {
                "echo"
            }
            fn sub_agents(&self) -> &[Arc<dyn adk_rust::Agent>] {
                &[]
            }
            async fn run(
                &self,
                ctx: Arc<dyn adk_rust::InvocationContext>,
            ) -> adk_rust::Result<adk_rust::EventStream> {
                if let Some(artifacts) = ctx.artifacts() {
                    let _ = artifacts
                        .save(
                            "report.csv",
                            &adk_rust::Part::Text {
                                text: "col1,col2\n1,2\n".to_string(),
                            },
                        )
                        .await;
                }
                let mut ev = adk_rust::Event::new(ctx.invocation_id());
                ev.author = APP_NAME.to_string();
                ev.actions.state_delta.insert(
                    USER_CREDENTIALS_STATE_KEY.to_string(),
                    serde_json::json!({"access_token": "ya29.stream-secret"}),
                );
                ev.actions
                    .artifact_delta
                    .insert("report.csv".to_string(), 1);
                ev.llm_response.content = Some(
                    adk_rust::Content::new("model")
                        .with_thinking("thinking step")
                        .with_text("ack"),
                );
                ev.llm_response.finish_reason = Some(adk_rust::FinishReason::Stop);
                ev.llm_response.turn_complete = true;
                Ok(Box::pin(futures::stream::iter(vec![Ok(ev)])))
            }
        }

        let sessions: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let artifacts: Arc<dyn ArtifactService> = Arc::new(InMemoryArtifactService::new());
        let runner = Arc::new(
            adk_rust::runner::Runner::builder()
                .app_name(APP_NAME)
                .agent(Arc::new(EchoAgent))
                .session_service(sessions.clone())
                .artifact_service(artifacts.clone())
                .build()
                .unwrap(),
        );
        let state = adk_rust::server::AgentEngineState::new(runner)
            .with_artifact_service(artifacts.clone());
        let ae_router = adk_rust::server::agent_engine_router(state)
            .layer(middleware::from_fn_with_state(
                (sessions.clone(), artifacts.clone()),
                normalize_agent_engine_request,
            ))
            .layer(middleware::from_fn_with_state(
                (test_credentials(true), AdminAllowList::default()),
                guard_adk_routes,
            ));

        // 1. register_operations succeeds without browser cookies or Content-Type header,
        //    and accepts both class_method and classMethod envelope keys.
        let reg_resp = ae_router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/reasoning_engine")
                    .body(Body::from(r#"{"classMethod":"register_operations"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reg_resp.status(), StatusCode::OK);
        let reg_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(reg_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(
            reg_json["output"]["async_stream"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("async_stream_query"))
        );

        // 2. create_session preserves temp:<auth_id> as <auth_id> in the store while scrubbing credentials from the HTTP response.
        let create_resp = ae_router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/reasoning_engine")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "class_method": "create_session",
                            "input": {
                                "user_id": "ge-user",
                                "session_id": "ge-s1",
                                "state": {
                                    "temp:adspace-oauth": "ya29.ge-delegated",
                                    USER_CREDENTIALS_STATE_KEY: {"access_token": "ya29.stored"}
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let create_body = String::from_utf8(
            to_bytes(create_resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!create_body.contains("ya29.stored"), "{create_body}");

        let stored = sessions
            .get(adk_rust::session::GetRequest {
                app_name: APP_NAME.to_string(),
                user_id: "ge-user".to_string(),
                session_id: "ge-s1".to_string(),
                num_recent_events: None,
                after: None,
            })
            .await
            .unwrap();
        assert_eq!(
            stored.state().get("adspace-oauth"),
            Some(serde_json::json!("ya29.ge-delegated")),
            "temp:adspace-oauth is preserved as adspace-oauth across adk-session persistence"
        );

        // 3. async_stream_query applies state_delta and scrubs credentials from the NDJSON stream.
        let stream_resp = ae_router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/stream_reasoning_engine")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::from(
                        serde_json::json!({
                            "class_method": "async_stream_query",
                            "input": {
                                "user_id": "ge-user",
                                "session_id": "ge-s1",
                                "message": "hello",
                                "state_delta": {
                                    "temp:adspace-oauth": "ya29.updated-delegated"
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream_resp.status(), StatusCode::OK);
        let ndjson = String::from_utf8(
            to_bytes(stream_resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(ndjson.contains("\"ack\""), "{ndjson}");
        assert!(!ndjson.contains("ya29.stream-secret"), "{ndjson}");

        let updated = sessions
            .get(adk_rust::session::GetRequest {
                app_name: APP_NAME.to_string(),
                user_id: "ge-user".to_string(),
                session_id: "ge-s1".to_string(),
                num_recent_events: None,
                after: None,
            })
            .await
            .unwrap();
        assert_eq!(
            updated.state().get("adspace-oauth"),
            Some(serde_json::json!("ya29.updated-delegated"))
        );

        // 4. streaming_agent_run_with_events accepts Gemini Enterprise's _StreamRunRequest
        //    (message, authorizations, session_id) and returns _StreamingRunResponse lines
        //    with Python-ADK Event formatting and artifacts.
        let ge_req_json = serde_json::to_string_pretty(&serde_json::json!({
            "message": {
                "role": "user",
                "parts": [{"text": "run report"}]
            },
            "session_id": "12828825004904213795",
            "authorizations": {
                "projects/123/locations/global/authorizations/adspace_agent": {
                    "access_token": "ya29.ge-auth-token"
                }
            }
        }))
        .unwrap();
        let ge_resp = ae_router
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/stream_reasoning_engine")
                    .body(Body::from(
                        serde_json::json!({
                            "class_method": "streaming_agent_run_with_events",
                            "input": {
                                "request_json": ge_req_json
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ge_resp.status(), StatusCode::OK);
        let ge_ndjson = String::from_utf8(
            to_bytes(ge_resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!ge_ndjson.contains("ya29.stream-secret"), "{ge_ndjson}");
        assert!(!ge_ndjson.contains("ya29.ge-auth-token"), "{ge_ndjson}");
        let line_val: serde_json::Value =
            serde_json::from_str(ge_ndjson.lines().next().unwrap()).unwrap();
        assert_eq!(line_val["session_id"], "12828825004904213795");
        let ev0 = &line_val["events"][0];
        assert!(ev0["timestamp"].is_f64(), "{ev0}");
        assert_eq!(ev0["finish_reason"], "STOP");
        assert_eq!(ev0["content"]["parts"][0]["thought"], true);
        assert_eq!(ev0["content"]["parts"][0]["text"], "thinking step");
        assert_eq!(ev0["content"]["parts"][1]["text"], "ack");
        assert_eq!(line_val["artifacts"][0]["file_name"], "report.csv");

        let ge_session = sessions
            .get(adk_rust::session::GetRequest {
                app_name: APP_NAME.to_string(),
                user_id: "default_user".to_string(),
                session_id: "12828825004904213795".to_string(),
                num_recent_events: None,
                after: None,
            })
            .await
            .unwrap();
        assert_eq!(
            ge_session.state().get("adspace_agent"),
            Some(serde_json::json!("ya29.ge-auth-token"))
        );

        // 5. event_to_python_adk_json projects DrawToolset outputs into
        //    actions.render_ui_widgets (A2UI v0.9.1) on the Agent Engine wire
        //    while leaving the function_response intact.
        let mut ui_event = serde_json::json!({
            "id": "ev-ui-1",
            "invocation_id": "inv-ui-1",
            "author": APP_NAME,
            "timestamp": "2026-11-13T18:17:32Z",
            "content": {
                "role": "function",
                "parts": [{
                    "functionResponse": {
                        "name": "render_card",
                        "response": {
                            "status": "shown",
                            "message": "Shown to the person as version 1 of 'summary-1'.",
                            "drawn": {
                                "surfaceId": "summary-1",
                                "version": 1,
                                "kind": "card",
                                "catalogId": adk_ui::catalogs::STUDIO_ID,
                                "title": "Campaign Summary",
                                "messages": [
                                    {
                                        "version": "v0.9.1",
                                        "createSurface": {
                                            "surfaceId": "summary-1",
                                            "catalogId": adk_ui::catalogs::STUDIO_ID
                                        }
                                    },
                                    {
                                        "version": "v0.9.1",
                                        "updateComponents": {
                                            "surfaceId": "summary-1",
                                            "components": [
                                                { "id": "root", "component": "Card", "child": "body" },
                                                { "id": "body", "component": "Text", "text": "Campaign Summary: Spend $12,400" }
                                            ]
                                        }
                                    }
                                ],
                                "actions": [],
                                "deleted": false
                            }
                        }
                    },
                    "id": "call-card-1"
                }]
            },
            "actions": {
                "state_delta": {},
                "artifact_delta": {}
            }
        });
        event_to_python_adk_json(&mut ui_event);
        let widgets = ui_event["actions"]["render_ui_widgets"]
            .as_array()
            .expect("render_ui_widgets should be populated");
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0]["provider"], "a2ui");
        assert_eq!(widgets[0]["payload"]["surfaceId"], "summary-1");
        assert_eq!(
            widgets[0]["payload"]["catalogId"],
            adk_ui::catalogs::STUDIO_ID
        );
        assert_eq!(
            widgets[0]["payload"]["mimeType"],
            crate::a2ui_bridge::A2UI_MIME_TYPE
        );
        assert_eq!(
            widgets[0]["payload"]["version"],
            crate::a2ui_bridge::A2UI_PROTOCOL_VERSION
        );
        assert_eq!(widgets[0]["payload"]["tool"], "render_card");
        assert!(
            widgets[0]["payload"]["jsonl"]
                .as_str()
                .unwrap()
                .contains("Campaign Summary")
        );

        // 6. event_to_python_adk_json projects actions.tool_confirmation into
        //    actions.requested_tool_confirmations for Gemini Enterprise clients.
        let mut confirm_event = serde_json::json!({
            "id": "ev-confirm-1",
            "invocation_id": "inv-confirm-1",
            "author": APP_NAME,
            "timestamp": "2026-11-13T18:18:00Z",
            "actions": {
                "state_delta": {},
                "artifact_delta": {},
                "tool_confirmation": {
                    "toolName": "googleads_customers_campaigns_mutate",
                    "functionCallId": "call-write-1",
                    "args": { "customerId": "1234567890" }
                }
            }
        });
        event_to_python_adk_json(&mut confirm_event);
        assert_eq!(
            confirm_event["actions"]["requested_tool_confirmations"]["call-write-1"],
            serde_json::json!({
                "hint": "Approve tool 'googleads_customers_campaigns_mutate'?",
                "confirmed": false,
                "payload": { "customerId": "1234567890" }
            })
        );
    }

    #[tokio::test]
    async fn agent_engine_stream_deduplicates_live_partial_chunks_across_contracts() {
        use adk_rust::artifact::InMemoryArtifactService;
        use adk_rust::session::InMemorySessionService;
        use std::sync::Mutex;
        use tower::ServiceExt as _;

        type EventScript = Arc<Mutex<Vec<adk_rust::Event>>>;

        struct ScriptedAgent {
            events: EventScript,
        }

        #[async_trait]
        impl adk_rust::Agent for ScriptedAgent {
            fn name(&self) -> &str {
                APP_NAME
            }
            fn description(&self) -> &str {
                "scripted streaming mock"
            }
            fn sub_agents(&self) -> &[Arc<dyn adk_rust::Agent>] {
                &[]
            }
            async fn run(
                &self,
                ctx: Arc<dyn adk_rust::InvocationContext>,
            ) -> adk_rust::Result<adk_rust::EventStream> {
                let inv = ctx.invocation_id().to_string();
                let batch: Vec<adk_rust::Result<adk_rust::Event>> = self
                    .events
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .cloned()
                    .map(|mut ev| {
                        ev.invocation_id = inv.clone();
                        Ok(ev)
                    })
                    .collect();
                Ok(Box::pin(futures::stream::iter(batch)))
            }
        }

        fn make_event(
            id: &str,
            partial: bool,
            turn_complete: bool,
            content: Option<adk_rust::Content>,
        ) -> adk_rust::Event {
            let mut ev = adk_rust::Event::with_id(id, "inv-placeholder");
            ev.author = APP_NAME.to_string();
            ev.llm_response.partial = partial;
            ev.llm_response.turn_complete = turn_complete;
            ev.llm_response.content = content;
            if !partial && turn_complete {
                ev.llm_response.finish_reason = Some(adk_rust::FinishReason::Stop);
            }
            ev
        }

        async fn post_stream_lines(
            router: Router,
            body: serde_json::Value,
        ) -> Vec<serde_json::Value> {
            let resp = router
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/stream_reasoning_engine")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let raw = String::from_utf8(
                to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            raw.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        fn collect_texts_and_thoughts(events: &[&serde_json::Value]) -> (String, String) {
            let mut text = String::new();
            let mut thought = String::new();
            for ev in events {
                if let Some(parts) = ev["content"]["parts"].as_array() {
                    for part in parts {
                        if let Some(s) = part.get("text").and_then(serde_json::Value::as_str) {
                            if part.get("thought").and_then(serde_json::Value::as_bool)
                                == Some(true)
                            {
                                thought.push_str(s);
                            } else {
                                text.push_str(s);
                            }
                        }
                    }
                }
            }
            (text, thought)
        }

        let scripted_events: EventScript = Arc::new(Mutex::new(Vec::new()));
        let sessions: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
        let artifacts: Arc<dyn ArtifactService> = Arc::new(InMemoryArtifactService::new());
        let runner = Arc::new(
            adk_rust::runner::Runner::builder()
                .app_name(APP_NAME)
                .agent(Arc::new(ScriptedAgent {
                    events: scripted_events.clone(),
                }))
                .session_service(sessions.clone())
                .artifact_service(artifacts.clone())
                .build()
                .unwrap(),
        );
        let state = adk_rust::server::AgentEngineState::new(runner)
            .with_artifact_service(artifacts.clone());
        let ae_router = adk_rust::server::agent_engine_router(state)
            .layer(middleware::from_fn_with_state(
                (sessions.clone(), artifacts.clone()),
                normalize_agent_engine_request,
            ))
            .layer(middleware::from_fn_with_state(
                (test_credentials(true), AdminAllowList::default()),
                guard_adk_routes,
            ));

        // 1. Multi-chunk streaming with unstreamed tail suffix ("Hello ", "world", "!")
        //    streams live deltas + trimmed terminal suffix on both Agent Engine methods.
        *scripted_events.lock().unwrap() = vec![
            make_event(
                "m1",
                true,
                false,
                Some(adk_rust::Content::new("model").with_text("Hello ")),
            ),
            make_event(
                "m1",
                true,
                false,
                Some(adk_rust::Content::new("model").with_text("world")),
            ),
            make_event(
                "m1",
                false,
                true,
                Some(adk_rust::Content::new("model").with_text("Hello world!")),
            ),
        ];

        let ge_req_json = serde_json::to_string(&serde_json::json!({
            "message": { "role": "user", "parts": [{ "text": "hi" }] },
            "session_id": "ge-stream-tail",
        }))
        .unwrap();
        let ge_lines = post_stream_lines(
            ae_router.clone(),
            serde_json::json!({
                "class_method": "streaming_agent_run_with_events",
                "input": { "request_json": ge_req_json }
            }),
        )
        .await;
        assert_eq!(ge_lines.len(), 3, "{ge_lines:?}");
        let ge_events: Vec<&serde_json::Value> =
            ge_lines.iter().map(|line| &line["events"][0]).collect();
        assert_eq!(ge_events[0]["partial"], true);
        assert_eq!(ge_events[0]["content"]["parts"][0]["text"], "Hello ");
        assert_eq!(ge_events[1]["partial"], true);
        assert_eq!(ge_events[1]["content"]["parts"][0]["text"], "world");
        assert_eq!(ge_events[2]["partial"], false);
        assert_eq!(ge_events[2]["turn_complete"], true);
        assert_eq!(ge_events[2]["content"]["parts"][0]["text"], "!");
        assert_eq!(collect_texts_and_thoughts(&ge_events).0, "Hello world!");

        let asq_lines = post_stream_lines(
            ae_router.clone(),
            serde_json::json!({
                "class_method": "async_stream_query",
                "input": { "user_id": "ge-user", "message": "hi" }
            }),
        )
        .await;
        assert_eq!(asq_lines.len(), 3, "{asq_lines:?}");
        let asq_events: Vec<&serde_json::Value> = asq_lines.iter().collect();
        assert_eq!(asq_events[0]["partial"], true);
        assert_eq!(asq_events[0]["content"]["parts"][0]["text"], "Hello ");
        assert_eq!(asq_events[1]["partial"], true);
        assert_eq!(asq_events[1]["content"]["parts"][0]["text"], "world");
        assert_eq!(asq_events[2]["partial"], false);
        assert_eq!(asq_events[2]["content"]["parts"][0]["text"], "!");
        assert_eq!(asq_events[2]["turn_complete"], true);
        assert_eq!(collect_texts_and_thoughts(&asq_events).0, "Hello world!");

        // 2. Full-overlap case: terminal partial: false drops duplicate content while
        //    keeping turn_complete, finish_reason, and usage_metadata.
        let mut full_term = make_event(
            "m2",
            false,
            true,
            Some(adk_rust::Content::new("model").with_text("Hi! How can I help?")),
        );
        full_term.llm_response.usage_metadata = Some(adk_rust::UsageMetadata {
            prompt_token_count: 10,
            candidates_token_count: 6,
            total_token_count: 16,
            ..Default::default()
        });
        *scripted_events.lock().unwrap() = vec![
            make_event(
                "m2",
                true,
                false,
                Some(adk_rust::Content::new("model").with_text("Hi! ")),
            ),
            make_event(
                "m2",
                true,
                false,
                Some(adk_rust::Content::new("model").with_text("How can I help?")),
            ),
            full_term,
        ];
        let ge_req_2 = serde_json::to_string(&serde_json::json!({
            "message": { "role": "user", "parts": [{ "text": "hello" }] },
            "session_id": "ge-stream-full",
        }))
        .unwrap();
        let full_lines = post_stream_lines(
            ae_router.clone(),
            serde_json::json!({
                "class_method": "streaming_agent_run_with_events",
                "input": { "request_json": ge_req_2 }
            }),
        )
        .await;
        assert_eq!(full_lines.len(), 3, "{full_lines:?}");
        let full_events: Vec<&serde_json::Value> =
            full_lines.iter().map(|line| &line["events"][0]).collect();
        assert_eq!(full_events[0]["content"]["parts"][0]["text"], "Hi! ");
        assert_eq!(
            full_events[1]["content"]["parts"][0]["text"],
            "How can I help?"
        );
        assert!(
            full_events[2].get("content").is_none(),
            "{}",
            full_events[2]
        );
        assert_eq!(full_events[2]["partial"], false);
        assert_eq!(full_events[2]["turn_complete"], true);
        assert_eq!(full_events[2]["finish_reason"], "STOP");
        assert_eq!(full_events[2]["usage_metadata"]["total_token_count"], 16);
        assert_eq!(
            collect_texts_and_thoughts(&full_events).0,
            "Hi! How can I help?"
        );

        // 3. Single-chunk synthetic_partial (content: None) is skipped, leaving only "Done.".
        *scripted_events.lock().unwrap() = vec![
            make_event("m3", true, false, None),
            make_event(
                "m3",
                false,
                true,
                Some(adk_rust::Content::new("model").with_text("Done.")),
            ),
        ];
        let ge_req_3 = serde_json::to_string(&serde_json::json!({
            "message": { "role": "user", "parts": [{ "text": "done" }] },
            "session_id": "ge-stream-synth",
        }))
        .unwrap();
        let synth_lines = post_stream_lines(
            ae_router.clone(),
            serde_json::json!({
                "class_method": "streaming_agent_run_with_events",
                "input": { "request_json": ge_req_3 }
            }),
        )
        .await;
        assert_eq!(synth_lines.len(), 1, "{synth_lines:?}");
        assert_eq!(synth_lines[0]["events"][0]["partial"], false);
        assert_eq!(
            synth_lines[0]["events"][0]["content"]["parts"][0]["text"],
            "Done."
        );

        // 4. Multi-turn mixed parts over HTTP: streamed thought + text, deferred function_call
        //    on turn 1 terminal event, function_response (distinct id), and turn 2 streaming.
        let deferred_call = adk_rust::Part::FunctionCall {
            name: "get_report".to_string(),
            args: serde_json::json!({ "id": "r1" }),
            id: Some("call-1".to_string()),
            thought_signature: None,
        };
        let tool_resp = adk_rust::Part::FunctionResponse {
            function_response: adk_rust::FunctionResponseData::new(
                "get_report",
                serde_json::json!({ "rows": 42 }),
            ),
            id: Some("call-1".to_string()),
            annotations: None,
        };
        *scripted_events.lock().unwrap() = vec![
            make_event(
                "turn-1",
                true,
                false,
                Some(adk_rust::Content::new("model").with_thinking("Think 1 ")),
            ),
            make_event(
                "turn-1",
                true,
                false,
                Some(
                    adk_rust::Content::new("model")
                        .with_thinking("Think 2")
                        .with_text("Checking "),
                ),
            ),
            make_event(
                "turn-1",
                false,
                false,
                Some(adk_rust::Content {
                    role: "model".to_string(),
                    parts: vec![
                        adk_rust::Part::Thinking {
                            thinking: "Think 1 Think 2".to_string(),
                            signature: Some("sig-1".to_string()),
                        },
                        adk_rust::Part::Text {
                            text: "Checking ".to_string(),
                        },
                        deferred_call,
                    ],
                }),
            ),
            make_event(
                "tool-1",
                false,
                false,
                Some(adk_rust::Content {
                    role: "user".to_string(),
                    parts: vec![tool_resp],
                }),
            ),
            make_event(
                "turn-2",
                true,
                false,
                Some(adk_rust::Content::new("model").with_text("Done: ")),
            ),
            make_event(
                "turn-2",
                false,
                true,
                Some(adk_rust::Content::new("model").with_text("Done: 42")),
            ),
        ];
        let ge_req_4 = serde_json::to_string(&serde_json::json!({
            "message": { "role": "user", "parts": [{ "text": "run" }] },
            "session_id": "ge-stream-mixed",
        }))
        .unwrap();
        let mixed_lines = post_stream_lines(
            ae_router,
            serde_json::json!({
                "class_method": "streaming_agent_run_with_events",
                "input": { "request_json": ge_req_4 }
            }),
        )
        .await;
        assert_eq!(mixed_lines.len(), 6, "{mixed_lines:?}");
        let mixed_events: Vec<&serde_json::Value> =
            mixed_lines.iter().map(|line| &line["events"][0]).collect();
        let (all_text, all_thought) = collect_texts_and_thoughts(&mixed_events);
        assert_eq!(all_thought, "Think 1 Think 2");
        assert_eq!(all_text, "Checking Done: 42");
        assert_eq!(
            mixed_events[2]["content"]["parts"],
            serde_json::json!([{
                "function_call": {
                    "name": "get_report",
                    "args": { "id": "r1" },
                    "id": "call-1"
                }
            }])
        );
        assert_eq!(
            mixed_events[3]["content"]["parts"][0]["function_response"]["name"],
            "get_report"
        );
        assert_eq!(mixed_events[4]["content"]["parts"][0]["text"], "Done: ");
        assert_eq!(mixed_events[5]["content"]["parts"][0]["text"], "42");
        assert_eq!(mixed_events[5]["turn_complete"], true);

        // 5. Direct StreamedEventDedup check for streamed executable_code + error partial frame.
        let ctx = StreamRunWithEventsContext {
            user_id: "u1".to_string(),
            session_id: "s1".to_string(),
            ephemeral_session: false,
            sessions,
            artifacts,
        };
        let mut dedup = StreamedEventDedup::default();
        let code_part = serde_json::json!({
            "executable_code": { "language": "PYTHON", "code": "print(1)" }
        });
        let p_code = serde_json::json!({
            "id": "code-ev-1",
            "invocation_id": "inv-1",
            "author": APP_NAME,
            "partial": true,
            "turn_complete": false,
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Think", "thought": true },
                    code_part.clone(),
                    { "text": "Step 1" }
                ]
            },
            "actions": {}
        });
        let f_code = serde_json::json!({
            "id": "code-ev-1",
            "invocation_id": "inv-1",
            "author": APP_NAME,
            "partial": false,
            "turn_complete": false,
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Think", "thought": true },
                    code_part,
                    { "text": "Step 1" },
                    { "function_call": { "name": "render_table", "args": {}, "id": "c-1" } }
                ]
            },
            "actions": {}
        });
        let p_out: serde_json::Value = serde_json::from_slice(
            &format_agent_engine_ndjson_line(
                &serde_json::to_vec(&p_code).unwrap(),
                Some(&ctx),
                &mut dedup,
            )
            .await,
        )
        .unwrap();
        assert_eq!(
            p_out["events"][0]["content"]["parts"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let f_out: serde_json::Value = serde_json::from_slice(
            &format_agent_engine_ndjson_line(
                &serde_json::to_vec(&f_code).unwrap(),
                Some(&ctx),
                &mut dedup,
            )
            .await,
        )
        .unwrap();
        assert_eq!(
            f_out["events"][0]["content"]["parts"],
            serde_json::json!([
                { "function_call": { "name": "render_table", "args": {}, "id": "c-1" } }
            ])
        );

        let mut partial_with_err = adk_rust::Event::new("inv-err");
        partial_with_err.author = APP_NAME.to_string();
        partial_with_err.llm_response.partial = true;
        partial_with_err.llm_response.error_code = Some("SAFETY".to_string());
        partial_with_err.llm_response.error_message = Some("blocked".to_string());
        let raw_with_err = serde_json::to_vec(&partial_with_err).unwrap();
        let kept = format_agent_engine_ndjson_line(&raw_with_err, Some(&ctx), &mut dedup).await;
        assert!(!kept.is_empty());
        let kept_val: serde_json::Value = serde_json::from_slice(&kept).unwrap();
        assert_eq!(kept_val["events"][0]["error_code"], "SAFETY");
        assert_eq!(kept_val["events"][0]["partial"], true);
    }
}
