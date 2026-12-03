//! HTTP service for booting clients: the menu script, progress events,
//! loaders for UEFI HTTP Boot, and ISO images with Range support (iPXE's
//! `sanboot` reads them block by block).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::arch::Arch;
use crate::boot::http_base;
use crate::catalog;
use crate::menu::{self, MenuInput};
use crate::state::{Shared, parse_mac};

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/boot.ipxe", get(boot_script))
        .route("/event", get(event))
        .route("/iso/{*path}", get(iso).head(iso))
        .route("/loader/{arch}/{file}", get(loader))
        .with_state(shared)
}

fn text(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

async fn boot_script(
    State(s): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let base = http_base(&s);
    let Some(mac) = q.get("mac").and_then(|m| parse_mac(m)) else {
        return text(menu::bootstrap(&base));
    };
    let arch = Arch::from_ipxe(
        q.get("buildarch").map_or("", String::as_str),
        q.get("platform").map_or("", String::as_str),
    );
    let ip = match peer {
        SocketAddr::V4(a) => Some(*a.ip()),
        SocketAddr::V6(_) => None,
    };
    s.note_client(mac, arch, None);
    let version = q.get("version").map_or("", String::as_str);
    if let Some(a) = arch
        && !version.starts_with(crate::assets::IPXE_VERSION)
    {
        let ip = match peer {
            SocketAddr::V4(a) => Some(*a.ip()),
            SocketAddr::V6(_) => None,
        };
        s.event(
            Some(mac),
            ip,
            "upgrade",
            format!("iPXE {version:?} -> {}", crate::assets::IPXE_VERSION),
        );
        return text(menu::upgrade(&base, a));
    }
    s.event(
        Some(mac),
        ip,
        "script",
        format!("iPXE {}", arch.map_or("?".into(), |a| a.to_string())),
    );
    let images = catalog::scan(&s.cfg.iso_dir);
    let mac_s = q.get("mac").cloned().unwrap_or_default();
    text(menu::render(&MenuInput {
        base: &base,
        mac: &mac_s,
        arch,
        images: &images,
        timeout_secs: s.cfg.menu.timeout_secs,
        default: &s.cfg.menu.default,
    }))
}

async fn event(
    State(s): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let stage: String = q
        .get("stage")
        .map(|v| {
            v.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(32)
                .collect()
        })
        .unwrap_or_default();
    let mac = q.get("mac").and_then(|m| parse_mac(m));
    let ip = match peer {
        SocketAddr::V4(a) => Some(*a.ip()),
        SocketAddr::V6(_) => None,
    };
    let detail: String = q
        .get("iso")
        .cloned()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    if !stage.is_empty() {
        s.event(mac, ip, &stage, detail);
    }
    // iPXE waits forever on an empty 204; answer with a body.
    text("ok\n".into())
}

async fn loader(
    State(s): State<Arc<Shared>>,
    Path((arch, file)): Path<(String, String)>,
) -> Response {
    let Some(a) = Arch::from_dir(&arch) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let data = if file == "wimboot" {
        crate::assets::wimboot(a)
    } else {
        crate::assets::loader(a, &file)
    };
    let Some(data) = data else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let _ = s;
    ([(header::CONTENT_TYPE, "application/efi")], data).into_response()
}

async fn iso(
    State(s): State<Arc<Shared>>,
    method: Method,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    let images = catalog::scan(&s.cfg.iso_dir);
    let Some(img) = catalog::find(&images, &path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let file_path = s.cfg.iso_dir.join(&img.rel);
    serve_range(&file_path, img.size, &method, &headers).await
}

/// Serves a file with single-range support (RFC 9110 §14). Multiple ranges
/// are answered with the whole file, which RFC 9110 allows.
pub async fn serve_range(
    path: &std::path::Path,
    size: u64,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| http_range_header::parse_range_header(v).ok())
        .map(|r| r.validate(size));
    let (status, start, len) = match range {
        Some(Ok(ranges)) if ranges.len() == 1 => {
            let r = &ranges[0];
            (
                StatusCode::PARTIAL_CONTENT,
                *r.start(),
                r.end() - r.start() + 1,
            )
        }
        Some(Err(_)) => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            resp.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}")).unwrap(),
            );
            return resp;
        }
        _ => (StatusCode::OK, 0, size),
    };
    let mut resp = if method == Method::HEAD {
        Response::new(Body::empty())
    } else {
        let mut f = match tokio::fs::File::open(path).await {
            Ok(f) => f,
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        };
        if f.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Response::new(Body::from_stream(ReaderStream::with_capacity(
            f.take(len),
            256 * 1024,
        )))
    };
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if status == StatusCode::PARTIAL_CONTENT {
        h.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{}/{size}", start + len - 1)).unwrap(),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn get_range(
        path: &std::path::Path,
        size: u64,
        range: Option<&str>,
        head: bool,
    ) -> Response {
        let mut h = HeaderMap::new();
        if let Some(r) = range {
            h.insert(header::RANGE, HeaderValue::from_str(r).unwrap());
        }
        let m = if head { Method::HEAD } else { Method::GET };
        serve_range(path, size, &m, &h).await
    }

    #[tokio::test]
    async fn ranges() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.iso");
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 256) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let n = data.len() as u64;

        let r = get_range(&p, n, None, false).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(to_bytes(r.into_body(), usize::MAX).await.unwrap(), data);

        let r = get_range(&p, n, Some("bytes=2048-4095"), false).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 2048-4095/10000");
        assert_eq!(r.headers()[header::CONTENT_LENGTH], "2048");
        assert_eq!(
            to_bytes(r.into_body(), usize::MAX).await.unwrap(),
            data[2048..4096]
        );

        let r = get_range(&p, n, Some("bytes=9990-"), false).await;
        assert_eq!(
            to_bytes(r.into_body(), usize::MAX).await.unwrap(),
            data[9990..]
        );

        let r = get_range(&p, n, Some("bytes=20000-30000"), false).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes */10000");

        let r = get_range(&p, n, None, true).await;
        assert_eq!(r.headers()[header::CONTENT_LENGTH], "10000");
        assert!(
            to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
