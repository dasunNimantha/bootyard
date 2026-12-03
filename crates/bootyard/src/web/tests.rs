//! Router tests: setup, login, CSRF, sessions, machines (boot once,
//! per-machine default) and the pages.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt;

use super::*;

const MAC: &str = "bc:24:11:1f:be:79";

struct App {
    st: Shared,
    _dir: tempfile::TempDir,
    cookies: Vec<(String, String)>,
}

fn enc(s: &str) -> String {
    serde_urlencoded::to_string([("x", s)]).unwrap()[2..].to_owned()
}

impl App {
    /// With admin login on (`[ui] auth = true`).
    fn new() -> Self {
        Self::with("[ui]\nauth = true\n")
    }

    /// The default: no login.
    fn open() -> Self {
        Self::with("")
    }

    fn with(extra: &str) -> Self {
        let (boot, dir) = crate::http::tests::shared_with_image_cfg(extra);
        let store = boot.store.clone().unwrap();
        App {
            st: AppState::new(boot, store),
            _dir: dir,
            cookies: Vec::new(),
        }
    }

    async fn send(&mut self, req: Request<Body>) -> (StatusCode, String, axum::http::HeaderMap) {
        let mut req = req;
        req.extensions_mut()
            .insert(ConnectInfo("192.0.2.9:4000".parse::<SocketAddr>().unwrap()));
        let r = router(self.st.clone()).oneshot(req).await.unwrap();
        for v in r.headers().get_all(header::SET_COOKIE) {
            let s = v.to_str().unwrap();
            let kv = s.split(';').next().unwrap();
            let (k, val) = kv.split_once('=').unwrap();
            self.cookies.retain(|(n, _)| n != k);
            if !val.is_empty() {
                self.cookies.push((k.into(), val.into()));
            }
        }
        let (status, headers) = (r.status(), r.headers().clone());
        let body = axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned(), headers)
    }

    fn cookie(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    async fn page(&mut self, uri: &str) -> (StatusCode, String, axum::http::HeaderMap) {
        let req = Request::get(uri)
            .header(header::COOKIE, self.cookie())
            .body(Body::empty())
            .unwrap();
        self.send(req).await
    }

    async fn post(&mut self, uri: &str, form: &str) -> (StatusCode, String, axum::http::HeaderMap) {
        let req = Request::post(uri)
            .header(header::COOKIE, self.cookie())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.send(req).await
    }

    fn csrf(html: &str) -> String {
        let i = html.find("name=\"csrf\" value=\"").expect("csrf field") + 19;
        html[i..i + 43].to_owned()
    }

    async fn setup(&mut self) -> String {
        let (_, html, _) = self.page("/setup").await;
        let c = Self::csrf(&html);
        let token = std::fs::read_to_string(self.st.setup_token_path()).unwrap();
        let (s, _, _) = self
            .post("/setup", &format!("csrf={c}&token={}&username=admin&password=admin+pass+123&password2=admin+pass+123", token.trim()))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (_, html, _) = self.page("/").await;
        Self::csrf(&html)
    }

    /// A machine that has booted once.
    fn seen(&self) {
        let m = crate::state::parse_mac(MAC).unwrap();
        self.st
            .boot
            .note_client(m, Some(crate::arch::Arch::X64Efi), Some("pc".into()));
        self.st.boot.event(
            Some(m),
            Some("10.99.0.50".parse().unwrap()),
            "dhcp-offer",
            "x".into(),
        );
    }

    fn next_file(&self) -> std::path::PathBuf {
        self.st
            .boot
            .cfg
            .state_dir
            .join("next")
            .join(MAC.replace(':', "-"))
    }
}

#[tokio::test]
async fn setup_login_csrf_and_sessions() {
    let mut app = App::new();
    let (s, _, h) = app.page("/").await;
    assert_eq!(
        (s, h.get("location").unwrap().to_str().unwrap()),
        (StatusCode::SEE_OTHER, "/setup")
    );
    let (_, html, _) = app.page("/setup").await;
    let c = App::csrf(&html);
    let (s, html, _) = app.post("/setup", &format!("csrf={c}&token=wrong&username=admin&password=admin+pass+123&password2=admin+pass+123")).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(html.contains("setup token is wrong"));
    // Setup forms need the pre-login CSRF cookie too.
    let saved = app.cookies.clone();
    app.cookies.clear();
    let (s, _, _) = app
        .post("/setup", &format!("csrf={c}&token=x&username=admin"))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    app.cookies = saved;

    let c = app.setup().await;
    assert!(!app.st.setup_token_path().exists());
    assert_eq!(app.st.store.admin_count().unwrap(), 1);
    // A second setup is refused.
    let (s, _, h) = app.page("/setup").await;
    assert_eq!(
        (s, h.get("location").unwrap().to_str().unwrap()),
        (StatusCode::SEE_OTHER, "/login")
    );

    // CSRF is required on every POST.
    app.seen();
    let (s, _, _) = app
        .post(&format!("/machines/{MAC}/info"), "name=x&note=")
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = app
        .post(
            &format!("/machines/{MAC}/info"),
            "csrf=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&name=x&note=",
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = app
        .post(
            &format!("/machines/{MAC}/info"),
            &format!("csrf={c}&name={}&note=desk", enc("<b>lab</b>")),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, html, _) = app.page("/machines").await;
    assert!(html.contains("&#60;b&#62;lab&#60;/b&#62;") && !html.contains("<b>lab"));
    // Security headers.
    let (_, _, h) = app.page("/").await;
    let csp = h.get("content-security-policy").unwrap().to_str().unwrap();
    assert!(csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"));

    // Signed out: pages need a session, htmx gets a redirect header.
    let (s, _, _) = app.post("/logout", &format!("csrf={c}")).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    for p in ["/", "/images", "/machines", "/events", "/settings", "/live"] {
        let (s, _, h) = app.page(p).await;
        assert_eq!(
            (s, h.get("location").unwrap().to_str().unwrap()),
            (StatusCode::SEE_OTHER, "/login"),
            "{p}"
        );
    }
    let req = Request::get("/live")
        .header("hx-request", "true")
        .body(Body::empty())
        .unwrap();
    let (s, _, h) = app.send(req).await;
    assert_eq!(
        (s, h["hx-redirect"].to_str().unwrap()),
        (StatusCode::UNAUTHORIZED, "/login")
    );

    // Log in again: wrong password, then right.
    let (_, html, _) = app.page("/login").await;
    let pre = App::csrf(&html);
    let (s, _, _) = app
        .post(
            "/login",
            &format!("csrf={pre}&username=admin&password=wrong+password"),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, h) = app
        .post(
            "/login",
            &format!("csrf={pre}&username=admin&password=admin+pass+123"),
        )
        .await;
    assert_eq!(
        (s, h["location"].to_str().unwrap()),
        (StatusCode::SEE_OTHER, "/")
    );
    let (s, _, _) = app.page("/settings").await;
    assert_eq!(s, StatusCode::OK);
    let audit = app.st.store.recent_audit(10).unwrap();
    let actions: Vec<&str> = audit.iter().map(|a| a.action.as_str()).collect();
    assert_eq!(actions, ["login", "machine renamed", "setup"]);
}

#[tokio::test]
async fn login_is_throttled_per_address() {
    let mut app = App::new();
    app.setup().await;
    app.cookies.retain(|(k, _)| k != auth::SESSION_COOKIE);
    let (_, html, _) = app.page("/login").await;
    let pre = App::csrf(&html);
    for _ in 0..10 {
        app.post(
            "/login",
            &format!("csrf={pre}&username=admin&password=nope"),
        )
        .await;
    }
    let (s, html, _) = app
        .post(
            "/login",
            &format!("csrf={pre}&username=admin&password=admin+pass+123"),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(html.contains("Too many failed attempts"));
}

#[tokio::test]
async fn boot_once_writes_the_next_file_and_checks_the_image() {
    let mut app = App::new();
    let c = app.setup().await;
    let url = format!("/machines/{MAC}/boot-once");
    // Unknown machine.
    let (s, _, _) = app.post(&url, &format!("csrf={c}&image=test.iso")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    app.seen();
    for bad in [
        "nope.iso",
        "../../etc/passwd",
        "/etc/passwd",
        "",
        "test.iso/../x",
    ] {
        let (s, html, _) = app
            .post(&url, &format!("csrf={c}&image={}", enc(bad)))
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert!(html.contains("in the library"));
        assert!(!app.next_file().exists());
    }
    // A path-traversal MAC is not a machine.
    let (s, _, _) = app
        .post(
            "/machines/..%2F..%2Fx/boot-once",
            &format!("csrf={c}&image=test.iso"),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // The dash form of the MAC works too.
    let (s, _, _) = app
        .post(
            "/machines/bc-24-11-1f-be-79/boot-once",
            &format!("csrf={c}&image=test.iso"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(
        std::fs::read_to_string(app.next_file()).unwrap(),
        "test.iso\n"
    );
    let (_, html, _) = app.page(&format!("/machines/{MAC}")).await;
    assert!(
        html.contains("The next boot starts <b>test.iso</b>"),
        "{html}"
    );
    // The boot menu uses it once.
    let menu = crate::http::tests::menu_for(&app.st.boot, "bc-24-11-1f-be-79").await;
    assert!(
        menu.contains("choose --default iso0 --timeout 1000 "),
        "{menu}"
    );
    assert!(!app.next_file().exists());
    // Set and cancel.
    app.post(&url, &format!("csrf={c}&image=local")).await;
    assert_eq!(std::fs::read_to_string(app.next_file()).unwrap(), "local\n");
    let (s, _, _) = app
        .post(&format!("{url}/cancel"), &format!("csrf={c}"))
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(!app.next_file().exists());
    let audit = app.st.store.recent_audit(10).unwrap();
    assert_eq!(audit[0].action, "boot once cancelled");
    assert!(audit.iter().any(|a| a.target == format!("{MAC} test.iso")));
}

#[tokio::test]
async fn machine_default_changes_the_menu() {
    let mut app = App::new();
    let c = app.setup().await;
    app.seen();
    let url = format!("/machines/{MAC}/default");
    let menu = || crate::http::tests::menu_for(&app.st.boot, "bc-24-11-1f-be-79");
    assert!(menu().await.contains("choose --default local "));
    let (s, _, _) = app.post(&url, &format!("csrf={c}&image=..%2Fx.iso")).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _, _) = app.post(&url, &format!("csrf={c}&image=test.iso")).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let menu = || crate::http::tests::menu_for(&app.st.boot, "bc-24-11-1f-be-79");
    assert!(
        menu()
            .await
            .contains("choose --default iso0 --timeout 10000 ")
    );
    let (_, html, _) = app.page("/machines").await;
    assert!(html.contains("test.iso"));
    let (_, html, _) = app.page(&format!("/machines/{MAC}")).await;
    assert!(
        html.contains("<option value=\"test.iso\" selected>"),
        "{html}"
    );
    // Back to the global default.
    let (s, _, _) = app.post(&url, &format!("csrf={c}&image=")).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let menu = || crate::http::tests::menu_for(&app.st.boot, "bc-24-11-1f-be-79");
    assert!(menu().await.contains("choose --default local "));
    assert_eq!(app.st.store.machine_default(MAC).unwrap(), None);
}

#[tokio::test]
async fn pages_render() {
    let mut app = App::new();
    let c = app.setup().await;
    app.seen();
    app.st.boot.event(
        None,
        Some("10.99.0.50".parse().unwrap()),
        "hook-nbd",
        "test.iso".into(),
    );
    let (s, html, _) = app.page("/").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("hx-get=\"/live\"") && html.contains("hx-trigger=\"every 2s\""));
    assert!(html.contains("machines seen today"));
    let (s, html, _) = app.page("/live").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!html.contains("<html"), "a fragment");
    let ia = html.find("ISO attached").unwrap();
    let ib = html.find("DHCP").unwrap();
    assert!(ia < ib, "newest first: {html}");
    assert!(html.contains(">pc</a>"), "host name shown: {html}");

    let (s, html, _) = app.page("/images").await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        html.contains("test.iso") && html.contains("ready"),
        "{html}"
    );

    let (s, html, _) = app.page(&format!("/machines/{MAC}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("UEFI x64") && html.contains("10.99.0.50"));
    let (s, _, _) = app.page("/machines/00:00:00:00:00:01").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = app.page("/machines/nonsense").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    for i in 0..60 {
        app.st.boot.event(
            Some(crate::state::parse_mac(MAC).unwrap()),
            None,
            "tftp",
            format!("file{i}"),
        );
    }
    let (s, html, _) = app.page(&format!("/events?client={MAC}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("Page 1 of 2") && html.contains("file59") && !html.contains("file5<"));
    let (_, html, _) = app
        .page(&format!("/events?client={}&page=2", enc(MAC)))
        .await;
    assert!(
        html.contains("Page 2 of 2") && html.contains("file0<"),
        "{html}"
    );
    let (_, html, _) = app.page("/events?client=10.0.0.1").await;
    assert!(html.contains("No events."));

    let (s, html, _) = app.page("/settings").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("DHCP mode") && html.contains("proxy") && html.contains("Audit log"));

    // Forget the machine (htmx post).
    let req = Request::post(format!("/machines/{MAC}/forget"))
        .header(header::COOKIE, app.cookie())
        .header("hx-request", "true")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("csrf={c}")))
        .unwrap();
    let (s, _, h) = app.send(req).await;
    assert_eq!(
        (s, h["hx-redirect"].to_str().unwrap()),
        (StatusCode::OK, "/machines")
    );
    assert!(app.st.store.machine(MAC).unwrap().is_none());

    // Assets are embedded.
    for (a, t) in [
        ("style.css", "text/css"),
        ("htmx.min.js", "text/javascript"),
        ("app.js", "text/javascript"),
        ("icons.svg", "image/svg+xml"),
        ("favicon.svg", "image/svg+xml"),
    ] {
        let (s, _, h) = app.page(&format!("/assets/{a}")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(h[header::CONTENT_TYPE].to_str().unwrap().starts_with(t));
    }
    let (s, _, _) = app.page("/assets/../Cargo.toml").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn change_password_ends_sessions() {
    let mut app = App::new();
    let c = app.setup().await;
    let (s, html, _) = app
        .post(
            "/settings/password",
            &format!("csrf={c}&current=wrong&password=new+password+1&password2=new+password+1"),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(html.contains("current password is wrong"));
    let (s, _, _) = app
        .post(
            "/settings/password",
            &format!(
                "csrf={c}&current=admin+pass+123&password=new+password+1&password2=new+password+1"
            ),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (s, _, h) = app.page("/").await;
    assert_eq!(
        (s, h["location"].to_str().unwrap()),
        (StatusCode::SEE_OTHER, "/login")
    );
    let (_, html, _) = app.page("/login").await;
    let pre = App::csrf(&html);
    let (s, _, _) = app
        .post(
            "/login",
            &format!("csrf={pre}&username=admin&password=new+password+1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn without_auth_pages_open_but_posts_need_the_csrf_token() {
    let mut app = App::open();
    // No setup, no login.
    let (s, html, _) = app.page("/").await;
    assert_eq!(s, StatusCode::OK, "{html}");
    assert!(!html.contains("Log out"));
    let (s, _, h) = app.page("/login").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h[header::LOCATION], "/");
    assert!(!app.st.setup_token_path().exists());
    // A change with the page's token works; without it, it's refused.
    // The form token is the double-submit cookie's value.
    let c = app
        .cookies
        .iter()
        .find(|(k, _)| k == "bootyard_csrf")
        .map(|(_, v)| v.clone())
        .expect("csrf cookie");
    let (s, _, _) = app
        .post("/machines/aa:bb:cc:dd:ee:ff/forget", "csrf=wrong")
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = app
        .post("/machines/aa:bb:cc:dd:ee:ff/forget", &format!("csrf={c}"))
        .await;
    assert_ne!(s, StatusCode::FORBIDDEN);
    // The settings page explains how to turn sign-in on.
    let (_, html, _) = app.page("/settings").await;
    assert!(html.contains("auth = true"));
}
