//! HTTP service for booting clients: the menu script, progress events,
//! loaders for UEFI HTTP Boot, and ISO images with Range support (iPXE's
//! `sanboot` reads them block by block).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::arch::Arch;
use crate::boot::http_base;
use crate::library::Status;
use crate::menu::{self, MenuInput, MenuItem};
use crate::state::{Shared, parse_mac};

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/boot.ipxe", get(boot_script))
        .route("/event", get(event))
        .route("/iso/{*path}", get(iso).head(iso))
        .route("/loader/{arch}/{file}", get(loader))
        .route("/win/{file}/{*path}", get(win_file).head(win_file))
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
    let secure_boot = q.get("sb").is_some_and(|v| v == "01");
    s.event(
        Some(mac),
        ip,
        "script",
        format!(
            "iPXE {}{}",
            arch.map_or("?".into(), |a| a.to_string()),
            if secure_boot { ", Secure Boot on" } else { "" }
        ),
    );
    let lib = s.library.clone();
    let items = tokio::task::spawn_blocking(move || lib.items())
        .await
        .unwrap_or_default();
    let items: Vec<MenuItem> = items
        .into_iter()
        .map(|it| {
            let state = match &it.status {
                Status::Ready(r) => match arch {
                    Some(a) if !r.analysis.boots_on(a) => Err(format!("not for {a}")),
                    Some(a) if secure_boot && !r.analysis.secure_boot_ok(a) => {
                        Err("needs Secure Boot off".into())
                    }
                    _ => Ok(r.analysis.summary()),
                },
                Status::Copying => Err("still copying".into()),
                Status::Failed(e) => Err(short(e)),
            };
            let windows = matches!(
                &it.status,
                Status::Ready(r) if r.analysis.kind == crate::iso::Kind::Windows
            );
            MenuItem {
                image: it.image,
                state,
                windows,
            }
        })
        .collect();
    let mac_s = q.get("mac").cloned().unwrap_or_default();
    // One-shot choice for this machine: <state_dir>/next/<mac> names an
    // image; it is used once.
    let next_file = s
        .cfg
        .state_dir
        .join("next")
        .join(crate::state::mac_str(&mac).replace(':', "-"));
    let next = std::fs::read_to_string(&next_file)
        .ok()
        .map(|t| t.trim().to_string());
    if next.is_some() {
        let _ = std::fs::remove_file(&next_file);
    }
    let (default, timeout) = match &next {
        Some(n) => (n.as_str(), 1),
        None => (s.cfg.menu.default.as_str(), s.cfg.menu.timeout_secs),
    };
    text(menu::render(&MenuInput {
        base: &base,
        mac: &mac_s,
        arch,
        items: &items,
        timeout_secs: timeout,
        default,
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

/// Files for booting Windows: the ISO's own (from their UDF extents) and the
/// two bootyard adds (`winpeshl.ini` starts `bootyard.cmd` instead of Setup).
async fn win_file(
    State(s): State<Arc<Shared>>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    Path((file, path)): Path<(String, String)>,
) -> Response {
    let lib = s.library.clone();
    let p = path.clone();
    let Ok(Some((iso, ready))) = tokio::task::spawn_blocking(move || lib.ready(&p)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match file.as_str() {
        "winpeshl.ini" => text(crate::windows::WINPESHL.into()),
        "bootyard.ini" => {
            let mac = q.get("mac").cloned().unwrap_or_default();
            s.event(parse_mac(&mac), None, "win-boot", path.clone());
            let pw = crate::smb::password(&s.cfg.state_dir).unwrap_or_default();
            text(crate::windows::agent_ini(&s, &path, &mac, &pw))
        }
        "autounattend.xml" => match &s.cfg.windows.unattend {
            Some(f) => match std::fs::read(f) {
                Ok(d) => ([(header::CONTENT_TYPE, "application/xml")], d).into_response(),
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            },
            None => StatusCode::NOT_FOUND.into_response(),
        },
        "yard-agent.exe" => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            crate::windows::AGENT_X86_64,
        )
            .into_response(),
        name => {
            let Some((_, ex)) = ready.analysis.win_files.iter().find(|(n, _)| n == name) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let image = Arc::new(crate::viso::VirtualImage::from_extents(ex));
            serve_virtual(iso, image, &method, &headers).await
        }
    }
}

fn short(e: &str) -> String {
    let e = e.split(':').next().unwrap_or(e);
    e.chars().take(40).collect()
}

async fn iso(
    State(s): State<Arc<Shared>>,
    method: Method,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    let lib = s.library.clone();
    let p = path.clone();
    let Ok(Some((file, ready))) = tokio::task::spawn_blocking(move || lib.ready(&p)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_virtual(file, ready.image.clone(), &method, &headers).await
}

/// Serves a virtual image with single-range support.
pub async fn serve_virtual(
    file: std::path::PathBuf,
    image: Arc<crate::viso::VirtualImage>,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let size = image.len();
    let (status, start, len) = match parse_range(headers, size) {
        Err(resp) => return resp,
        Ok(r) => r,
    };
    let mut resp = if method == Method::HEAD {
        Response::new(Body::empty())
    } else {
        let Ok(f) = std::fs::File::open(&file) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let f = Arc::new(f);
        const CHUNK: u64 = 256 * 1024;
        let stream = futures_util::stream::unfold((start, start + len), move |(pos, end)| {
            let f = f.clone();
            let image = image.clone();
            async move {
                if pos >= end {
                    return None;
                }
                let n = CHUNK.min(end - pos) as usize;
                let r = tokio::task::spawn_blocking(move || {
                    let mut buf = vec![0u8; n];
                    image.read_at(&f, pos, &mut buf).map(|got| {
                        buf.truncate(got);
                        buf
                    })
                })
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e)));
                match r {
                    Ok(buf) if !buf.is_empty() => {
                        let next = pos + buf.len() as u64;
                        Some((
                            Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)),
                            (next, end),
                        ))
                    }
                    Ok(_) => None,
                    Err(e) => Some((Err(e), (end, end))),
                }
            }
        });
        Response::new(Body::from_stream(stream))
    };
    range_headers(&mut resp, status, start, len, size);
    resp
}

fn parse_range(headers: &HeaderMap, size: u64) -> Result<(StatusCode, u64, u64), Response> {
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| http_range_header::parse_range_header(v).ok())
        .map(|r| r.validate(size));
    match range {
        Some(Ok(ranges)) if ranges.len() == 1 => {
            let r = &ranges[0];
            Ok((
                StatusCode::PARTIAL_CONTENT,
                *r.start(),
                r.end() - r.start() + 1,
            ))
        }
        Some(Err(_)) => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            resp.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}")).unwrap(),
            );
            Err(resp)
        }
        _ => Ok((StatusCode::OK, 0, size)),
    }
}

fn range_headers(resp: &mut Response, status: StatusCode, start: u64, len: u64, size: u64) {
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
        let image = Arc::new(crate::viso::VirtualImage::new(size));
        serve_virtual(path.to_path_buf(), image, &m, &h).await
    }

    #[tokio::test]
    async fn ranges() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.iso");
        let data: Vec<u8> = (0..10_240u32).map(|i| (i % 256) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let n = data.len() as u64;

        let r = get_range(&p, n, None, false).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(to_bytes(r.into_body(), usize::MAX).await.unwrap(), data);

        let r = get_range(&p, n, Some("bytes=2048-4095"), false).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 2048-4095/10240");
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
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes */10240");

        let r = get_range(&p, n, None, true).await;
        assert_eq!(r.headers()[header::CONTENT_LENGTH], "10240");
        assert!(
            to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
