//! The admin web UI: server-rendered HTML with a little htmx, every asset
//! embedded in the binary, on its own HTTPS port. Separate from the boot
//! HTTP service (`crate::http`), which clients use without authentication.

pub mod auth;
mod boot;
mod pages;
mod settings;
pub mod tls;
mod views;

pub use pages::ensure_setup_token;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};

use crate::store::{AuditEntry, Session, Store};
use auth::{IpLimiter, PRELOGIN_COOKIE, SESSION_COOKIE};

pub const MAX_FORM_BYTES: usize = 64 * 1024;

pub struct AppState {
    /// The boot services' state: config, library, clients.
    pub boot: Arc<crate::state::Shared>,
    pub store: Arc<Store>,
    pub secure_cookies: bool,
    pub(crate) ip_limiter: Mutex<IpLimiter>,
    flashes: Mutex<HashMap<Vec<u8>, Flash>>,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(boot: Arc<crate::state::Shared>, store: Arc<Store>) -> Shared {
        Arc::new(Self {
            secure_cookies: !boot.cfg().ui.insecure_http,
            boot,
            store,
            ip_limiter: Mutex::new(IpLimiter::default()),
            flashes: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn set_flash(&self, sess: &Authed, flash: Flash) {
        let mut f = self.flashes.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() > 1000 {
            f.clear();
        }
        f.insert(sess.id_hash.clone(), flash);
    }

    pub(crate) fn take_flash(&self, sess: &Authed) -> Option<Flash> {
        self.flashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sess.id_hash)
    }

    pub fn setup_token_path(&self) -> PathBuf {
        setup_token_path(&self.boot.cfg().state_dir)
    }

    pub(crate) fn audit(&self, actor: &str, action: &str, target: &str, ip: IpAddr) {
        let e = AuditEntry {
            at: crate::store::now(),
            actor: actor.to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
            ip: ip.to_string(),
        };
        if let Err(err) = self.store.audit(&e) {
            tracing::error!("audit log: {err}");
        }
        tracing::info!(actor, action, target, %ip, "audit");
    }
}

pub fn setup_token_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join("setup-token")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub ok: bool,
    pub text: String,
}

impl Flash {
    pub fn ok(t: impl Into<String>) -> Self {
        Self {
            ok: true,
            text: t.into(),
        }
    }
    pub fn bad(t: impl Into<String>) -> Self {
        Self {
            ok: false,
            text: t.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Authed {
    pub id_hash: Vec<u8>,
    pub session: Session,
}

impl Authed {
    pub fn actor(&self) -> String {
        format!("admin:{}", self.session.username)
    }
}

#[derive(Debug, Clone)]
pub struct PreLogin(pub String);

#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

pub fn router(state: Shared) -> Router {
    let ui = Router::new()
        .route("/", get(boot::dashboard))
        .route("/live", get(boot::live))
        .route("/live/machines", get(boot::live_machines))
        .route("/setup", get(pages::setup_page).post(pages::setup_submit))
        .route("/login", get(pages::login_page).post(pages::login_submit))
        .route("/logout", post(pages::logout))
        .route("/images", get(boot::images))
        .route("/machines", get(boot::machines))
        .route("/machines/{mac}", get(boot::machine))
        .route("/machines/{mac}/info", post(boot::machine_info))
        .route("/machines/{mac}/default", post(boot::machine_default))
        .route("/machines/{mac}/boot-once", post(boot::boot_once))
        .route(
            "/machines/{mac}/boot-once/cancel",
            post(boot::boot_once_cancel),
        )
        .route("/machines/{mac}/forget", post(boot::forget))
        .route("/events", get(boot::events))
        .route("/settings", get(settings::index))
        .route("/settings/password", post(pages::change_password))
        .route("/settings/windows/answer", post(settings::answer_upload))
        .route(
            "/settings/windows/answer/delete",
            post(settings::answer_delete),
        )
        .route(
            "/settings/{tab}",
            get(settings::page).post(settings::submit),
        )
        .route("/pause", post(settings::pause))
        .layer(middleware::from_fn(detach_writes))
        .layer(middleware::from_fn_with_state(state.clone(), guard));
    Router::new()
        .merge(ui)
        .route("/healthz", get(|| async { "ok" }))
        .route("/assets/{file}", get(asset))
        .route(
            "/favicon.ico",
            get(|| async { Redirect::permanent("/assets/favicon.svg") }),
        )
        .layer(middleware::from_fn_with_state(state.clone(), allow_list))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// `[ui] allow`: only these addresses may use the UI at all.
async fn allow_list(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let ip = peer_ip(&req);
    if !st.boot.cfg().ui.allows(ip) {
        tracing::warn!(%ip, "admin UI request from an address not in [ui] allow");
        return (StatusCode::FORBIDDEN, "Not allowed from this address.").into_response();
    }
    next.run(req).await
}

pub(crate) fn peer_ip(req: &Request) -> IpAddr {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

/// Runs every POST in its own task, so a closed browser tab can't stop a
/// change halfway.
async fn detach_writes(req: Request, next: Next) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    match tokio::spawn(next.run(req)).await {
        Ok(r) => r,
        Err(e) => server_error(e),
    }
}

fn is_public(path: &str) -> bool {
    matches!(path, "/login" | "/setup")
}

/// Authentication and CSRF for every UI page.
async fn guard(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let ip = peer_ip(&req);
    let path = req.uri().path().to_owned();
    let cookies = req
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");
    if !st.boot.cfg().ui.auth {
        return open_access(&st, req, ip, &path, &cookies, next).await;
    }
    match st.store.admin_count() {
        Ok(0) if path != "/setup" => return Redirect::to("/setup").into_response(),
        Ok(_) => {}
        Err(e) => return server_error(e),
    }
    let (mut req, form) = if req.method() == Method::POST {
        match buffer_form(req).await {
            Ok((req, body)) => (req, Some(body)),
            Err(r) => return r.into_response(),
        }
    } else {
        (req, None)
    };
    req.extensions_mut().insert(ClientIp(ip));

    if is_public(&path) {
        let existing = auth::cookie(&cookies, PRELOGIN_COOKIE).map(str::to_owned);
        if let Some(form) = &form {
            let ok = match (&existing, form_field(form, "csrf")) {
                (Some(c), Some(f)) => auth::ct_eq(c, &f),
                _ => false,
            };
            if !ok {
                return (
                    StatusCode::FORBIDDEN,
                    "Form expired. Go back, reload the page and try again.",
                )
                    .into_response();
            }
        }
        let token = existing.unwrap_or_else(auth::random_token);
        req.extensions_mut().insert(PreLogin(token.clone()));
        let mut resp = next.run(req).await;
        let c = auth::set_cookie(PRELOGIN_COOKIE, &token, 3600, st.secure_cookies);
        if let Ok(v) = HeaderValue::from_str(&c) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
        return resp;
    }

    let Some(token) = auth::cookie(&cookies, SESSION_COOKIE) else {
        return login_redirect(&req);
    };
    let id_hash = auth::session_hash(token);
    let session = match st.store.session(&id_hash) {
        Ok(Some(s)) => s,
        Ok(None) => return login_redirect(&req),
        Err(e) => return server_error(e),
    };
    if let Some(form) = &form
        && !form_field(form, "csrf").is_some_and(|f| auth::ct_eq(&f, &session.csrf))
    {
        return (
            StatusCode::FORBIDDEN,
            "Invalid or missing CSRF token. Reload the page and try again.",
        )
            .into_response();
    }
    req.extensions_mut().insert(Authed { id_hash, session });
    next.run(req).await
}

/// `[ui] auth = false`: no login. Every browser still gets a CSRF token
/// (double-submit cookie) that POSTs must carry, so other websites can't
/// make changes through it; changes are audited as "admin".
async fn open_access(
    st: &Shared,
    req: Request,
    ip: IpAddr,
    path: &str,
    cookies: &str,
    next: Next,
) -> Response {
    if matches!(path, "/login" | "/setup" | "/logout" | "/settings/password") {
        return Redirect::to("/").into_response();
    }
    let (mut req, form) = if req.method() == Method::POST {
        match buffer_form(req).await {
            Ok((req, body)) => (req, Some(body)),
            Err(r) => return r.into_response(),
        }
    } else {
        (req, None)
    };
    let existing = auth::cookie(cookies, PRELOGIN_COOKIE).map(str::to_owned);
    if let Some(form) = &form {
        let ok = match (&existing, form_field(form, "csrf")) {
            (Some(c), Some(f)) => auth::ct_eq(c, &f),
            _ => false,
        };
        if !ok {
            return (
                StatusCode::FORBIDDEN,
                "Form expired. Reload the page and try again.",
            )
                .into_response();
        }
    }
    let token = existing.unwrap_or_else(auth::random_token);
    req.extensions_mut().insert(ClientIp(ip));
    req.extensions_mut().insert(Authed {
        id_hash: auth::session_hash(&token),
        session: crate::store::Session {
            admin_id: 0,
            username: "admin".into(),
            csrf: token.clone(),
        },
    });
    let mut resp = next.run(req).await;
    let c = auth::set_cookie(PRELOGIN_COOKIE, &token, 12 * 3600, st.secure_cookies);
    if let Ok(v) = HeaderValue::from_str(&c) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

fn login_redirect(req: &Request) -> Response {
    if req.headers().contains_key("hx-request") {
        let mut r = StatusCode::UNAUTHORIZED.into_response();
        r.headers_mut()
            .insert("hx-redirect", HeaderValue::from_static("/login"));
        r
    } else {
        Redirect::to("/login").into_response()
    }
}

async fn buffer_form(req: Request) -> Result<(Request, Bytes), (StatusCode, &'static str)> {
    let (parts, body) = req.into_parts();
    let is_form = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    if !is_form {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected a form submission",
        ));
    }
    let bytes = axum::body::to_bytes(body, MAX_FORM_BYTES)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Form too large"))?;
    Ok((Request::from_parts(parts, Body::from(bytes.clone())), bytes))
}

fn form_field(body: &[u8], name: &str) -> Option<String> {
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(body)
        .ok()?
        .into_iter()
        .find_map(|(k, v)| (k == name).then_some(v))
}

pub(crate) fn form_pairs(body: &[u8]) -> Vec<(String, String)> {
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(body).unwrap_or_default()
}

pub(crate) fn field<'a>(pairs: &'a [(String, String)], k: &str) -> &'a str {
    pairs
        .iter()
        .find(|(key, _)| key == k)
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

/// A redirect for htmx and plain form posts alike.
pub(crate) fn go(headers: &HeaderMap, to: &str) -> Response {
    if headers.contains_key("hx-request") {
        let mut r = StatusCode::OK.into_response();
        if let Ok(v) = HeaderValue::from_str(to) {
            r.headers_mut().insert("hx-redirect", v);
        }
        r
    } else {
        Redirect::to(to).into_response()
    }
}

pub(crate) fn server_error(e: impl std::fmt::Display) -> Response {
    tracing::error!("internal error: {e}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal error; see the bootyard log.",
    )
        .into_response()
}

/// A strict CSP (scripts and styles only from our own assets), no framing,
/// no sniffing, no referrer, no caching.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(
        h,
        "content-security-policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
    );
    set(h, "x-content-type-options", "nosniff");
    set(h, "x-frame-options", "DENY");
    set(h, "referrer-policy", "no-referrer");
    set(h, "cross-origin-opener-policy", "same-origin");
    if !h.contains_key(header::CACHE_CONTROL) {
        set(h, "cache-control", "no-store");
    }
    resp
}

const STYLE_CSS: &str = include_str!("../../static/style.css");
const HTMX_JS: &str = include_str!("../../static/htmx.min.js");
const APP_JS: &str = include_str!("../../static/app.js");
const ICONS_SVG: &str = include_str!("../../static/icons.svg");
const FAVICON_SVG: &str = include_str!("../../static/favicon.svg");

/// A short hash of the embedded assets: pages link `/assets/x?v=<hash>`, so
/// a new build is fetched at once even though assets are cached.
pub fn asset_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for a in [STYLE_CSS, HTMX_JS, APP_JS, ICONS_SVG, FAVICON_SVG] {
            h.update(a);
        }
        h.finalize()[..5]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    })
}

async fn asset(axum::extract::Path(file): axum::extract::Path<String>) -> Response {
    let (body, ctype) = match file.as_str() {
        "style.css" => (STYLE_CSS, "text/css; charset=utf-8"),
        "htmx.min.js" => (HTMX_JS, "text/javascript; charset=utf-8"),
        "app.js" => (APP_JS, "text/javascript; charset=utf-8"),
        "icons.svg" => (ICONS_SVG, "image/svg+xml"),
        "favicon.svg" => (FAVICON_SVG, "image/svg+xml"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, ctype),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

/// Opens the store, makes the certificate (unless plain HTTP) and the setup
/// token, and serves the admin UI until it fails.
pub async fn serve(boot: Arc<crate::state::Shared>, store: Arc<Store>) -> Result<(), String> {
    let cfg = &boot.cfg();
    let addr = cfg.ui.listen;
    let tls = if cfg.ui.insecure_http {
        None
    } else {
        let mut names = tls::subject_names(addr.ip());
        let a = boot.iface().addr.to_string();
        if !names.contains(&a) {
            names.push(a);
        }
        let cert = tls::ensure_self_signed(&cfg.state_dir.join("tls"), names)
            .map_err(|e| format!("admin UI certificate: {e}"))?;
        Some(tls_config(&cert.cert, &cert.key).map_err(|e| format!("admin UI TLS: {e}"))?)
    };
    let state = AppState::new(boot.clone(), store.clone());
    if !cfg.ui.auth {
        tracing::warn!(
            "admin UI without login ([ui] auth = false): anyone who can reach {addr} can change boot settings"
        );
    } else if store.admin_count().map_err(|e| e.to_string())? == 0 {
        ensure_setup_token(&state).map_err(|e| format!("setup token: {e}"))?;
        // The token itself stays out of the log (anyone reading the journal
        // could claim the admin account); only root and bootyard can read
        // the file.
        tracing::warn!(
            "no admin account yet: open the admin UI and enter the setup token from {}",
            state.setup_token_path().display()
        );
    }
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    match tls {
        None => {
            tracing::warn!(%addr, "admin UI on plain HTTP (ui.insecure_http = true)");
            let mut s = axum_server::bind(addr).http1_only();
            timeouts(s.http_builder());
            s.serve(app).await.map_err(|e| e.to_string())
        }
        Some(tls) => {
            tracing::info!("admin UI on https://{addr}/");
            let mut s = axum_server::bind_rustls(addr, tls).http1_only();
            timeouts(s.http_builder());
            s.serve(app).await.map_err(|e| e.to_string())
        }
    }
}

fn tls_config(
    cert: &std::path::Path,
    key: &std::path::Path,
) -> Result<axum_server::tls_rustls::RustlsConfig, Box<dyn std::error::Error>> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key)?;
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(axum_server::tls_rustls::RustlsConfig::from_config(
        Arc::new(cfg),
    ))
}

pub fn timeouts(b: &mut hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor>) {
    b.http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(std::time::Duration::from_secs(30));
}

#[cfg(test)]
mod tests;
