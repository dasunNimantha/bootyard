//! SQLite storage for the admin UI: the admin account and its sessions, the
//! audit log, the machines seen and their boot events. One file,
//! `<state_dir>/bootyard.db`, with versioned migrations.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};

pub const MIGRATIONS: &[&str] = &[
    // 1: initial schema.
    r#"
    CREATE TABLE admins (
        id INTEGER PRIMARY KEY,
        username TEXT NOT NULL UNIQUE,
        pw_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE sessions (
        id_hash BLOB PRIMARY KEY,
        admin_id INTEGER NOT NULL REFERENCES admins(id) ON DELETE CASCADE,
        csrf TEXT NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE TABLE audit (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        actor TEXT NOT NULL,
        action TEXT NOT NULL,
        target TEXT NOT NULL,
        ip TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE machines (
        mac TEXT PRIMARY KEY,
        name TEXT NOT NULL DEFAULT '',
        note TEXT NOT NULL DEFAULT '',
        default_image TEXT,
        hostname TEXT,
        first_seen INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        arch TEXT,
        last_ip TEXT,
        last_stage TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        client TEXT NOT NULL,
        stage TEXT NOT NULL,
        detail TEXT NOT NULL
    );
    CREATE INDEX events_client ON events (client, id);
    "#,
];

/// Audit entries kept.
pub const KEEP_AUDIT: i64 = 20_000;
/// Boot events kept.
pub const KEEP_EVENTS: i64 = 50_000;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Conflict(String),
    #[error("not found")]
    NotFound,
    #[error(
        "database schema version {found} is newer than this bootyard supports ({supported}); upgrade bootyard"
    )]
    TooNew { found: u32, supported: u32 },
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub fn now() -> i64 {
    crate::state::now() as i64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub at: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub ip: String,
}

#[derive(Debug, Clone)]
pub struct Admin {
    pub id: i64,
    pub username: String,
    pub pw_hash: String,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub admin_id: i64,
    pub username: String,
    pub csrf: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    pub name: String,
    pub note: String,
    pub default_image: Option<String>,
    pub hostname: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
    pub arch: Option<String>,
    pub last_ip: Option<String>,
    pub last_stage: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    pub id: i64,
    pub at: i64,
    pub client: String,
    pub stage: String,
    pub detail: String,
}

pub struct Store {
    conn: Mutex<Connection>,
}

const MACHINE_COLS: &str =
    "mac, name, note, default_image, hostname, first_seen, last_seen, arch, last_ip, last_stage";

fn machine_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Machine> {
    Ok(Machine {
        mac: r.get(0)?,
        name: r.get(1)?,
        note: r.get(2)?,
        default_image: r.get(3)?,
        hostname: r.get(4)?,
        first_seen: r.get(5)?,
        last_seen: r.get(6)?,
        arch: r.get(7)?,
        last_ip: r.get(8)?,
        last_stage: r.get(9)?,
    })
}

fn event_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        id: r.get(0)?,
        at: r.get(1)?,
        client: r.get(2)?,
        stage: r.get(3)?,
        detail: r.get(4)?,
    })
}

impl Store {
    /// Opens (creating if needed) the database with mode 0600 and migrates
    /// it.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // Boot events are written often; NORMAL is crash-safe with WAL and
        // loses at most the last moments on power loss.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let found: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let supported = MIGRATIONS.len() as u32;
        if found > supported {
            return Err(StoreError::TooNew { found, supported });
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as u32)?;
            tx.commit()?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------- audit

    pub fn audit(&self, e: &AuditEntry) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO audit (at, actor, action, target, ip) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![e.at, e.actor, e.action, e.target, e.ip],
        )?;
        let id = conn.last_insert_rowid();
        conn.execute("DELETE FROM audit WHERE id <= ?1", [id - KEEP_AUDIT])?;
        Ok(())
    }

    pub fn recent_audit(&self, limit: i64) -> Result<Vec<AuditEntry>> {
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT at, actor, action, target, ip FROM audit ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map([limit], |r| {
            Ok(AuditEntry {
                at: r.get(0)?,
                actor: r.get(1)?,
                action: r.get(2)?,
                target: r.get(3)?,
                ip: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------------ admins

    pub fn admin_count(&self) -> Result<i64> {
        Ok(self
            .conn()
            .query_row("SELECT COUNT(*) FROM admins", [], |r| r.get(0))?)
    }

    /// Creates the admin; fails if one exists (a replayed setup can't add a
    /// second one).
    pub fn create_admin(&self, username: &str, pw_hash: &str) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n: i64 = tx.query_row("SELECT COUNT(*) FROM admins", [], |r| r.get(0))?;
        if n > 0 {
            return Err(StoreError::Conflict(
                "an admin account already exists".into(),
            ));
        }
        tx.execute(
            "INSERT INTO admins (username, pw_hash, created_at) VALUES (?1, ?2, ?3)",
            params![username, pw_hash, now()],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn admin_by_name(&self, username: &str) -> Result<Option<Admin>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, username, pw_hash FROM admins WHERE username = ?1",
                [username],
                |r| {
                    Ok(Admin {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        pw_hash: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn admin(&self, id: i64) -> Result<Admin> {
        self.conn()
            .query_row(
                "SELECT id, username, pw_hash FROM admins WHERE id = ?1",
                [id],
                |r| {
                    Ok(Admin {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        pw_hash: r.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)
    }

    /// Changes the password and ends every session.
    pub fn set_admin_password(&self, admin_id: i64, pw_hash: &str) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE admins SET pw_hash = ?2 WHERE id = ?1",
            params![admin_id, pw_hash],
        )?;
        conn.execute("DELETE FROM sessions WHERE admin_id = ?1", [admin_id])?;
        Ok(())
    }

    /// Removes the admin and every session (`bootyard reset-admin`).
    pub fn reset_admin(&self) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sessions", [])?;
        tx.execute("DELETE FROM admins", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn create_session(
        &self,
        id_hash: &[u8],
        admin_id: i64,
        csrf: &str,
        expires_at: i64,
    ) -> Result<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now()])?;
        conn.execute(
            "INSERT INTO sessions (id_hash, admin_id, csrf, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![id_hash, admin_id, csrf, expires_at],
        )?;
        Ok(())
    }

    pub fn session(&self, id_hash: &[u8]) -> Result<Option<Session>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT s.admin_id, a.username, s.csrf FROM sessions s JOIN admins a ON a.id = s.admin_id
                 WHERE s.id_hash = ?1 AND s.expires_at > ?2",
                params![id_hash, now()],
                |r| Ok(Session { admin_id: r.get(0)?, username: r.get(1)?, csrf: r.get(2)? }),
            )
            .optional()?)
    }

    pub fn delete_session(&self, id_hash: &[u8]) -> Result<()> {
        self.conn()
            .execute("DELETE FROM sessions WHERE id_hash = ?1", [id_hash])?;
        Ok(())
    }

    // ---------------------------------------------------- machines, events

    /// Records a boot event, and when `client` is a MAC, the machine's last
    /// stage, time and address.
    pub fn record_event(
        &self,
        at: i64,
        client: &str,
        mac: Option<&str>,
        ip: Option<&str>,
        stage: &str,
        detail: &str,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO events (at, client, stage, detail) VALUES (?1, ?2, ?3, ?4)",
            params![at, client, stage, detail],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute("DELETE FROM events WHERE id <= ?1", [id - KEEP_EVENTS])?;
        if let Some(mac) = mac {
            tx.execute(
                "INSERT INTO machines (mac, first_seen, last_seen, last_ip, last_stage)
                 VALUES (?1, ?2, ?2, ?3, ?4)
                 ON CONFLICT (mac) DO UPDATE SET last_seen = ?2,
                   last_ip = COALESCE(?3, last_ip), last_stage = ?4",
                params![mac, at, ip, stage],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Notes a machine's firmware type and host name (from DHCP or iPXE).
    pub fn note_machine(
        &self,
        mac: &str,
        at: i64,
        arch: Option<&str>,
        hostname: Option<&str>,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO machines (mac, first_seen, last_seen, arch, hostname)
             VALUES (?1, ?2, ?2, ?3, ?4)
             ON CONFLICT (mac) DO UPDATE SET last_seen = ?2,
               arch = COALESCE(?3, arch), hostname = COALESCE(?4, hostname)",
            params![mac, at, arch, hostname],
        )?;
        Ok(())
    }

    /// Machines, most recently seen first.
    pub fn machines(&self) -> Result<Vec<Machine>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {MACHINE_COLS} FROM machines ORDER BY last_seen DESC, mac"
        ))?;
        let rows = st.query_map([], machine_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn machine(&self, mac: &str) -> Result<Option<Machine>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {MACHINE_COLS} FROM machines WHERE mac = ?1"),
                [mac],
                machine_row,
            )
            .optional()?)
    }

    pub fn set_machine_info(&self, mac: &str, name: &str, note: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE machines SET name = ?2, note = ?3 WHERE mac = ?1",
            params![mac, name, note],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Sets the image this machine's menu starts by default (`None`: the
    /// global default).
    pub fn set_machine_default(&self, mac: &str, image: Option<&str>) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE machines SET default_image = ?2 WHERE mac = ?1",
            params![mac, image],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    pub fn machine_default(&self, mac: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT default_image FROM machines WHERE mac = ?1",
                [mac],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Forgets a machine (its events are kept).
    pub fn delete_machine(&self, mac: &str) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM machines WHERE mac = ?1", [mac])?
            > 0)
    }

    /// Machines seen since `since`.
    pub fn machines_seen_since(&self, since: i64) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM machines WHERE last_seen >= ?1",
            [since],
            |r| r.get(0),
        )?)
    }

    /// Events newest first, optionally of one client only.
    pub fn events(&self, client: Option<&str>, limit: i64, offset: i64) -> Result<Vec<EventRow>> {
        self.events_where(client, false, limit, offset)
    }

    /// Like [`Store::events`]; `hide_leases` leaves out address-only DHCP
    /// leases (machines that didn't ask to boot).
    pub fn events_where(
        &self,
        client: Option<&str>,
        hide_leases: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<EventRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, at, client, stage, detail FROM events
             WHERE (?1 IS NULL OR client = ?1) AND (?2 = 0 OR stage != 'dhcp-lease')
             ORDER BY id DESC LIMIT ?3 OFFSET ?4",
        )?;
        let rows = st
            .query_map(params![client, hide_leases, limit, offset], event_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn event_count(&self, client: Option<&str>) -> Result<i64> {
        self.event_count_where(client, false)
    }

    pub fn event_count_where(&self, client: Option<&str>, hide_leases: bool) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM events
             WHERE (?1 IS NULL OR client = ?1) AND (?2 = 0 OR stage != 'dhcp-lease')",
            params![client, hide_leases],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = "bc:24:11:1f:be:79";

    #[test]
    fn migrates_on_disk_and_reopens() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("bootyard.db");
        let s = Store::open(&p).unwrap();
        s.note_machine(M, 5, Some("x64-efi"), None).unwrap();
        drop(s);
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let s = Store::open(&p).unwrap();
        assert_eq!(s.machines().unwrap().len(), 1);
    }

    #[test]
    fn admins_and_sessions() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.admin_count().unwrap(), 0);
        let id = s.create_admin("admin", "h1").unwrap();
        assert!(matches!(
            s.create_admin("other", "h"),
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(s.admin_by_name("admin").unwrap().unwrap().id, id);
        assert!(s.admin_by_name("nobody").unwrap().is_none());
        s.create_session(b"h", id, "csrf", now() + 60).unwrap();
        s.create_session(b"old", id, "csrf", now() - 1).unwrap();
        assert_eq!(s.session(b"h").unwrap().unwrap().username, "admin");
        assert!(s.session(b"old").unwrap().is_none());
        s.set_admin_password(id, "h2").unwrap();
        assert_eq!(s.admin(id).unwrap().pw_hash, "h2");
        assert!(
            s.session(b"h").unwrap().is_none(),
            "password change ends sessions"
        );
        s.create_session(b"h", id, "csrf", now() + 60).unwrap();
        s.delete_session(b"h").unwrap();
        assert!(s.session(b"h").unwrap().is_none());
        s.reset_admin().unwrap();
        assert_eq!(s.admin_count().unwrap(), 0);
    }

    #[test]
    fn audit_is_kept_newest_first() {
        let s = Store::open_in_memory().unwrap();
        for a in ["one", "two"] {
            s.audit(&AuditEntry {
                at: 1,
                actor: "admin:a".into(),
                action: a.into(),
                target: "t".into(),
                ip: "192.0.2.1".into(),
            })
            .unwrap();
        }
        let r = s.recent_audit(10).unwrap();
        assert_eq!(r[0].action, "two");
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn machines_and_events() {
        let s = Store::open_in_memory().unwrap();
        s.note_machine(M, 10, Some("bios"), Some("pc1")).unwrap();
        s.record_event(11, M, Some(M), Some("10.0.0.5"), "dhcp-offer", "bios")
            .unwrap();
        s.record_event(12, M, Some(M), None, "script", "iPXE")
            .unwrap();
        s.record_event(13, "10.0.0.9", None, None, "tftp", "x")
            .unwrap();
        s.note_machine(M, 14, None, None).unwrap();
        let m = s.machine(M).unwrap().unwrap();
        assert_eq!(
            (
                m.first_seen,
                m.last_seen,
                m.arch.as_deref(),
                m.hostname.as_deref()
            ),
            (10, 14, Some("bios"), Some("pc1"))
        );
        assert_eq!(m.last_ip.as_deref(), Some("10.0.0.5"), "kept when unknown");
        assert_eq!(m.last_stage, "script");
        assert_eq!(
            s.machines().unwrap().len(),
            1,
            "IP-only clients are not machines"
        );

        s.set_machine_info(M, "lab pc", "under the desk").unwrap();
        s.set_machine_default(M, Some("Linux/mint.iso")).unwrap();
        assert_eq!(
            s.machine_default(M).unwrap().as_deref(),
            Some("Linux/mint.iso")
        );
        s.set_machine_default(M, None).unwrap();
        assert_eq!(s.machine_default(M).unwrap(), None);
        assert_eq!(s.machine_default("00:00:00:00:00:00").unwrap(), None);
        assert!(matches!(
            s.set_machine_info("00:00:00:00:00:00", "x", ""),
            Err(StoreError::NotFound)
        ));
        assert_eq!(s.machine(M).unwrap().unwrap().name, "lab pc");

        let all = s.events(None, 10, 0).unwrap();
        assert_eq!(all.iter().map(|e| e.at).collect::<Vec<_>>(), [13, 12, 11]);
        let mine = s.events(Some(M), 1, 1).unwrap();
        assert_eq!(mine[0].stage, "dhcp-offer");
        assert_eq!(s.event_count(Some(M)).unwrap(), 2);
        assert_eq!(s.event_count(None).unwrap(), 3);
        assert_eq!(s.machines_seen_since(14).unwrap(), 1);
        assert_eq!(s.machines_seen_since(15).unwrap(), 0);

        assert!(s.delete_machine(M).unwrap());
        assert!(!s.delete_machine(M).unwrap());
        assert!(s.machine(M).unwrap().is_none());
        assert_eq!(s.event_count(Some(M)).unwrap(), 2, "events are kept");
    }
}
