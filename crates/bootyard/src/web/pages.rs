//! Setup, login, logout and settings.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};

use super::auth::{self, SESSION_COOKIE};
use super::views::{self, AuditRow, LoginPage, SettingsPage, SetupPage};
use super::{Authed, ClientIp, PreLogin, Shared, field, form_pairs, server_error};
use crate::store::{self, StoreError};

fn valid_username(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 64
        && u.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
}

/// Creates the one-time setup token if there's no token yet.
pub fn ensure_setup_token(st: &super::AppState) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = st.setup_token_path();
    if path.exists() {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    writeln!(f, "{}", auth::random_token())
}

fn read_setup_token(st: &super::AppState) -> Option<String> {
    std::fs::read_to_string(st.setup_token_path())
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn throttled(st: &Shared, ip: std::net::IpAddr) -> bool {
    !st.ip_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allowed(ip)
}

fn record_failure(st: &Shared, ip: std::net::IpAddr) {
    st.ip_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_failure(ip);
}

pub async fn setup_page(State(st): State<Shared>, Extension(pre): Extension<PreLogin>) -> Response {
    match st.store.admin_count() {
        Ok(0) => {}
        Ok(_) => return Redirect::to("/login").into_response(),
        Err(e) => return server_error(e),
    }
    if let Err(e) = ensure_setup_token(&st) {
        return server_error(e);
    }
    views::render(&SetupPage {
        csrf: pre.0,
        username: "admin".into(),
        error: None,
        token_path: st.setup_token_path().display().to_string(),
    })
}

pub async fn setup_submit(
    State(st): State<Shared>,
    Extension(pre): Extension<PreLogin>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    body: Bytes,
) -> Response {
    match st.store.admin_count() {
        Ok(0) => {}
        Ok(_) => return Redirect::to("/login").into_response(),
        Err(e) => return server_error(e),
    }
    let p = form_pairs(&body);
    let username = field(&p, "username").trim().to_owned();
    let page = |e: &str| {
        views::render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            &SetupPage {
                csrf: pre.0.clone(),
                username: username.clone(),
                error: Some(e.into()),
                token_path: st.setup_token_path().display().to_string(),
            },
        )
    };
    if throttled(&st, ip) {
        return page("Too many failed attempts. Wait 15 minutes and try again.");
    }
    if !read_setup_token(&st).is_some_and(|t| auth::ct_eq(&t, field(&p, "token").trim())) {
        record_failure(&st, ip);
        return page("The setup token is wrong.");
    }
    if !valid_username(&username) {
        return page("Username: up to 64 letters, digits, '.', '_', '-' or '@'.");
    }
    if field(&p, "password") != field(&p, "password2") {
        return page("The passwords don't match.");
    }
    let pw = field(&p, "password").to_owned();
    let hash = match tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return page(&e.to_string()),
        Err(e) => return server_error(e),
    };
    let id = match st.store.create_admin(&username, &hash) {
        Ok(id) => id,
        Err(StoreError::Conflict(_)) => return Redirect::to("/login").into_response(),
        Err(e) => return server_error(e),
    };
    let _ = std::fs::remove_file(st.setup_token_path());
    st.audit(
        &format!("admin:{username}"),
        "setup",
        "admin account created",
        ip,
    );
    start_session(&st, id, "/")
}

pub async fn login_page(Extension(pre): Extension<PreLogin>) -> Response {
    views::render(&LoginPage {
        csrf: pre.0,
        username: String::new(),
        error: None,
    })
}

pub async fn login_submit(
    State(st): State<Shared>,
    Extension(pre): Extension<PreLogin>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    body: Bytes,
) -> Response {
    let p = form_pairs(&body);
    let username = field(&p, "username").trim().to_owned();
    let fail = |m: &str| {
        views::render_status(
            StatusCode::UNAUTHORIZED,
            &LoginPage {
                csrf: pre.0.clone(),
                username: username.clone(),
                error: Some(m.into()),
            },
        )
    };
    if throttled(&st, ip) {
        return fail("Too many failed attempts from your address. Wait 15 minutes and try again.");
    }
    let admin = match st.store.admin_by_name(&username) {
        Ok(a) => a,
        Err(e) => return server_error(e),
    };
    let hash = admin
        .as_ref()
        .map(|a| a.pw_hash.clone())
        .unwrap_or_else(|| auth::dummy_hash().to_owned());
    let pw = field(&p, "password").to_owned();
    // Verify even for unknown accounts, so timing reveals nothing. Failures
    // are throttled per client address (IPv6 per /64), not per account, so
    // nobody can keep the only admin locked out.
    let good_pw = tokio::task::spawn_blocking(move || auth::verify_password(&pw, &hash))
        .await
        .unwrap_or(false);
    let Some(a) = admin.filter(|_| good_pw) else {
        record_failure(&st, ip);
        tracing::warn!(user = %username, %ip, "failed admin login");
        return fail("Wrong username or password.");
    };
    st.ip_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_success(ip);
    st.audit(&format!("admin:{}", a.username), "login", "admin UI", ip);
    start_session(&st, a.id, "/")
}

fn start_session(st: &Shared, admin_id: i64, to: &str) -> Response {
    let token = auth::random_token();
    let csrf = auth::random_token();
    if let Err(e) = st.store.create_session(
        &auth::session_hash(&token),
        admin_id,
        &csrf,
        store::now() + auth::SESSION_TTL_SECS,
    ) {
        return server_error(e);
    }
    let mut resp = Redirect::to(to).into_response();
    if let Ok(v) = HeaderValue::from_str(&auth::set_cookie(
        SESSION_COOKIE,
        &token,
        auth::SESSION_TTL_SECS,
        st.secure_cookies,
    )) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

fn clear_session_cookie(st: &Shared, mut resp: Response) -> Response {
    if let Ok(v) =
        HeaderValue::from_str(&auth::set_cookie(SESSION_COOKIE, "", 0, st.secure_cookies))
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

pub async fn logout(State(st): State<Shared>, Extension(sess): Extension<Authed>) -> Response {
    let _ = st.store.delete_session(&sess.id_hash);
    clear_session_cookie(&st, Redirect::to("/login").into_response())
}

fn settings_view(st: &Shared, sess: &Authed, error: Option<String>) -> Response {
    let audit = match st.store.recent_audit(200) {
        Ok(r) => r,
        Err(e) => return server_error(e),
    };
    let cfg = &st.boot.cfg;
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let menu_default = if cfg.menu.default == "local" {
        "boot from disk".to_string()
    } else {
        cfg.menu.default.clone()
    };
    let config = vec![
        (
            "Interface",
            format!("{} ({})", cfg.interface, st.boot.iface.addr),
        ),
        ("DHCP mode", format!("{:?}", cfg.dhcp.mode).to_lowercase()),
        ("Boot HTTP port", cfg.http_port.to_string()),
        ("NBD port", cfg.nbd_port.to_string()),
        ("SMB port", cfg.windows.smb_port.to_string()),
        (
            "Admin UI",
            format!(
                "{}://{}",
                if cfg.ui.insecure_http {
                    "http"
                } else {
                    "https"
                },
                cfg.ui.listen
            ),
        ),
        ("ISO folder", cfg.iso_dir.display().to_string()),
        ("State folder", cfg.state_dir.display().to_string()),
        (
            "Menu default",
            format!("{menu_default}, after {} s", cfg.menu.timeout_secs),
        ),
    ];
    views::render_status(
        status,
        &SettingsPage {
            l: views::Layout::new(st, sess, "settings"),
            error,
            config,
            audit: audit
                .into_iter()
                .map(|e| AuditRow {
                    at: views::fmt_time(e.at),
                    actor: e.actor,
                    action: e.action,
                    target: e.target,
                    ip: e.ip,
                })
                .collect(),
        },
    )
}

pub async fn settings(State(st): State<Shared>, Extension(sess): Extension<Authed>) -> Response {
    settings_view(&st, &sess, None)
}

pub async fn change_password(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    body: Bytes,
) -> Response {
    let p = form_pairs(&body);
    let a = match st.store.admin(sess.session.admin_id) {
        Ok(a) => a,
        Err(e) => return server_error(e),
    };
    let (cur, hash) = (field(&p, "current").to_owned(), a.pw_hash.clone());
    if !tokio::task::spawn_blocking(move || auth::verify_password(&cur, &hash))
        .await
        .unwrap_or(false)
    {
        return settings_view(&st, &sess, Some("The current password is wrong.".into()));
    }
    if field(&p, "password") != field(&p, "password2") {
        return settings_view(&st, &sess, Some("The new passwords don't match.".into()));
    }
    let pw = field(&p, "password").to_owned();
    let new_hash = match tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return settings_view(&st, &sess, Some(e.to_string())),
        Err(e) => return server_error(e),
    };
    if let Err(e) = st.store.set_admin_password(a.id, &new_hash) {
        return server_error(e);
    }
    st.audit(&sess.actor(), "password changed", "admin", ip);
    clear_session_cookie(&st, Redirect::to("/login").into_response())
}
