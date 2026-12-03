//! Passwords, sessions, CSRF tokens and login throttling for the admin UI.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const SESSION_COOKIE: &str = "bootyard_session";
/// Pre-login CSRF cookie (double-submit) for the login and setup forms.
pub const PRELOGIN_COOKIE: &str = "bootyard_csrf";
pub const SESSION_TTL_SECS: i64 = 12 * 3600;
pub const MIN_PASSWORD_LEN: usize = 12;
pub const MAX_PASSWORD_LEN: usize = 1024;

/// Per-IP throttle: at most this many failures per window.
const IP_MAX_FAILURES: u32 = 10;
const IP_WINDOW: Duration = Duration::from_secs(15 * 60);

/// 32 random bytes, base64url encoded (43 characters).
pub fn random_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("OS random number generator failed");
    URL_SAFE_NO_PAD.encode(b)
}

/// The session id is stored only as its SHA-256, so a leaked database does
/// not contain usable session cookies.
pub fn session_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("password must be at least {MIN_PASSWORD_LEN} characters")]
    TooShort,
    #[error("password is too long")]
    TooLong,
    #[error("could not hash password: {0}")]
    Hash(String),
}

pub fn check_password_policy(pw: &str) -> Result<(), PasswordError> {
    let n = pw.chars().count();
    if n < MIN_PASSWORD_LEN {
        Err(PasswordError::TooShort)
    } else if pw.len() > MAX_PASSWORD_LEN {
        Err(PasswordError::TooLong)
    } else {
        Ok(())
    }
}

/// Argon2id with the crate's default (OWASP-recommended) parameters.
pub fn hash_password(pw: &str) -> Result<String, PasswordError> {
    check_password_policy(pw)?;
    Argon2::default()
        .hash_password(pw.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| PasswordError::Hash(e.to_string()))
}

pub fn verify_password(pw: &str, phc: &str) -> bool {
    if pw.len() > MAX_PASSWORD_LEN {
        return false;
    }
    match PasswordHash::new(phc) {
        Ok(h) => Argon2::default().verify_password(pw.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

/// At most this many Argon2 computations at once (each uses about 19 MiB),
/// so a burst of login attempts can't exhaust memory or the blocking pool.
const KDF_CONCURRENCY: usize = 2;

/// Runs a password hash or verification on the blocking pool, waiting for
/// one of the [`KDF_CONCURRENCY`] slots first.
pub async fn kdf<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(KDF_CONCURRENCY);
    let _slot = SLOTS
        .acquire()
        .await
        .expect("the semaphore is never closed");
    tokio::task::spawn_blocking(f).await
}

/// A valid hash of a random password, verified against when the username is
/// unknown so both cases take the same time.
pub fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password(&random_token()).expect("hashing a random token"))
}

/// In-memory per-IP failure counter.
#[derive(Default)]
pub struct IpLimiter {
    entries: HashMap<IpAddr, (u32, Instant)>,
}

impl IpLimiter {
    /// True when `ip` may attempt a login now.
    pub fn allowed(&mut self, ip: IpAddr) -> bool {
        self.allowed_at(ip, Instant::now())
    }

    fn allowed_at(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = limit_key(ip);
        match self.entries.get(&ip) {
            Some((n, start)) if now.duration_since(*start) < IP_WINDOW => *n < IP_MAX_FAILURES,
            _ => true,
        }
    }

    pub fn record_failure(&mut self, ip: IpAddr) {
        self.record_failure_at(ip, Instant::now());
    }

    fn record_failure_at(&mut self, ip: IpAddr, now: Instant) {
        let ip = limit_key(ip);
        if self.entries.len() > 10_000 {
            self.entries
                .retain(|_, (_, start)| now.duration_since(*start) < IP_WINDOW);
        }
        let e = self.entries.entry(ip).or_insert((0, now));
        if now.duration_since(e.1) >= IP_WINDOW {
            *e = (0, now);
        }
        e.0 += 1;
    }

    pub fn record_success(&mut self, ip: IpAddr) {
        self.entries.remove(&limit_key(ip));
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// IPv6 clients usually control a whole /64, so they are throttled per /64;
/// IPv4-mapped addresses count as their IPv4 address.
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match canonical(ip) {
        IpAddr::V6(a) => {
            let s = a.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Reads one cookie value from a `Cookie` header.
pub fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

/// A `Set-Cookie` value with our fixed security attributes.
pub fn set_cookie(name: &str, value: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{name}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{}",
        if secure { "; Secure" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_urlsafe() {
        let a = random_token();
        assert_eq!(a.len(), 43);
        assert_ne!(a, random_token());
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
    }

    #[test]
    fn password_roundtrip() {
        assert!(hash_password("short").is_err());
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("correct horse batterY", &h));
        assert!(!verify_password("x", "not a hash"));
        assert!(!verify_password("x", dummy_hash()));
    }

    #[test]
    fn ip_limiter_window() {
        let mut l = IpLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..IP_MAX_FAILURES {
            assert!(l.allowed_at(ip, t0));
            l.record_failure_at(ip, t0);
        }
        assert!(!l.allowed_at(ip, t0));
        assert!(l.allowed_at("192.0.2.2".parse().unwrap(), t0));
        assert!(l.allowed_at(ip, t0 + IP_WINDOW));
        l.record_success(ip);
        assert!(l.allowed_at(ip, t0));
    }

    #[test]
    fn ipv6_is_limited_per_64() {
        let mut l = IpLimiter::default();
        let t0 = Instant::now();
        for i in 0..IP_MAX_FAILURES {
            l.record_failure_at(format!("2001:db8:1:2::{i:x}").parse().unwrap(), t0);
        }
        assert!(!l.allowed_at("2001:db8:1:2::ffff".parse().unwrap(), t0));
        assert!(l.allowed_at("2001:db8:1:3::1".parse().unwrap(), t0));
    }

    #[test]
    fn cookies() {
        let h = "a=1; bootyard_session=abc; b=2";
        assert_eq!(cookie(h, SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie(h, "missing"), None);
        assert_eq!(cookie("bootyard_sessionx=1", SESSION_COOKIE), None);
        let c = set_cookie(SESSION_COOKIE, "v", 60, true);
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.ends_with("Secure"));
        assert!(!set_cookie("a", "b", 0, false).contains("Secure"));
    }

    #[test]
    fn constant_time_eq() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "ab"));
    }
}
