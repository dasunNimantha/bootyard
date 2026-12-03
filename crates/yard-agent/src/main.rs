//! yard-agent: runs in Windows PE instead of Setup (started by
//! `winpeshl.ini`, which wimboot injects together with `bootyard.ini`).
//!
//! It starts the network, maps bootyard's read-only SMB share, attaches the
//! ISO as a virtual DVD drive, optionally sets the Windows 11 requirement
//! bypasses (only when bootyard is configured to), and starts Setup from the
//! DVD, so Setup behaves as if it had booted from a disc. Each step is
//! reported to bootyard and logged to X:\bootyard.log.
//!
//! WinPE restarts the machine when this program exits, so it waits for
//! Setup.
#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;

mod config {
    use super::HashMap;

    /// `key=value` lines (bootyard.ini).
    pub fn parse(text: &str) -> HashMap<String, String> {
        text.lines()
            .filter_map(|l| {
                let l = l.trim();
                if l.starts_with('#') || l.starts_with(';') {
                    return None;
                }
                let (k, v) = l.split_once('=')?;
                Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect()
    }
}

/// A minimal HTTP/1.0 GET (no TLS; the event endpoint is on the LAN).
fn http_get(host: &str, port: u16, path_and_query: &str) -> std::io::Result<()> {
    use std::io::{Read, Write};
    use std::time::Duration;
    let addr = format!("{host}:{port}");
    let sock = std::net::ToSocketAddrs::to_socket_addrs(&addr)?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    let mut s = std::net::TcpStream::connect_timeout(&sock, Duration::from_secs(3))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(
        s,
        "GET {path_and_query} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: yard-agent\r\n\r\n"
    )?;
    let mut sink = [0u8; 512];
    let _ = s.read(&mut sink);
    Ok(())
}

fn encode(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Storage::Vhd::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    /// Runs a console tool without a window; returns whether it succeeded.
    pub fn run(prog: &str, args: &[&str]) -> bool {
        Command::new(prog)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Attaches an ISO file read-only as a virtual DVD drive (kept after
    /// this process exits).
    pub fn attach_iso(path: &str) -> Result<(), u32> {
        let storage = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        let mut open = OPEN_VIRTUAL_DISK_PARAMETERS::default();
        open.Version = OPEN_VIRTUAL_DISK_VERSION_1;
        open.Anonymous.Version1.RWDepth = 1;
        let p = wide(path);
        let mut h: HANDLE = std::ptr::null_mut();
        // SAFETY: valid pointers to initialised structures and a
        // NUL-terminated path; the handle is closed below.
        let rc = unsafe {
            OpenVirtualDisk(
                &storage,
                p.as_ptr(),
                VIRTUAL_DISK_ACCESS_READ,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                &open,
                &mut h,
            )
        };
        if rc != 0 {
            return Err(rc);
        }
        let mut attach = ATTACH_VIRTUAL_DISK_PARAMETERS::default();
        attach.Version = ATTACH_VIRTUAL_DISK_VERSION_1;
        // SAFETY: `h` is the handle opened above.
        let rc = unsafe {
            AttachVirtualDisk(
                h,
                std::ptr::null_mut(),
                ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
                0,
                &attach,
                std::ptr::null(),
            )
        };
        // SAFETY: closing our own handle; the attachment is permanent.
        unsafe { CloseHandle(h) };
        if rc != 0 { Err(rc) } else { Ok(()) }
    }

    /// The drive holding Windows Setup media (C: to Z:).
    pub fn find_setup_drive() -> Option<String> {
        for l in b'C'..=b'Z' {
            let d = format!("{}:", l as char);
            for f in [
                "sources\\install.wim",
                "sources\\install.esd",
                "sources\\install.swm",
            ] {
                if std::path::Path::new(&format!("{d}\\{f}")).exists() {
                    return Some(d);
                }
            }
        }
        None
    }
}

#[cfg(windows)]
fn main() {
    use std::io::Write;
    use std::time::Duration;

    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "X:\\Windows".into());
    let mut logf = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("X:\\bootyard.log")
        .ok();
    let mut log = |m: &str| {
        if let Some(f) = logf.as_mut() {
            let _ = writeln!(f, "{m}");
        }
    };
    let cfg = std::fs::read_to_string(format!("{sys}\\System32\\bootyard.ini"))
        .map(|t| config::parse(&t))
        .unwrap_or_default();
    let get = |k: &str| cfg.get(k).cloned().unwrap_or_default();
    let server = get("server");
    let http_port: u16 = get("http_port").parse().unwrap_or(80);
    let mac = get("mac");
    let image = get("image");
    let event = |stage: &str, detail: &str| {
        let q = format!(
            "/event?stage={}&mac={}&iso={}",
            encode(stage),
            encode(&mac),
            encode(detail)
        );
        let _ = http_get(&server, http_port, &q);
    };
    log("yard-agent: starting the network (wpeinit)");
    win::run("wpeinit", &[]);

    // Network up: the event reaches bootyard.
    for _ in 0..60 {
        if http_get(
            &server,
            http_port,
            &format!("/event?stage=agent-start&mac={}", encode(&mac)),
        )
        .is_ok()
        {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    log(&format!("yard-agent: server {server}, image {image}"));

    let share = format!("\\\\{server}\\{}", get("share"));
    // Up to 5 minutes: right after a restart the server may still hold this
    // machine's previous connection for a few seconds.
    let mut mapped = false;
    for attempt in 0..150 {
        if win::run(
            "net",
            &[
                "use",
                &share,
                &get("password"),
                &format!("/user:{}", get("user")),
            ],
        ) {
            mapped = true;
            break;
        }
        if attempt % 15 == 14 {
            event("agent-waiting-smb", &format!("attempt {}", attempt + 1));
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if !mapped {
        log("yard-agent: could not connect to the share");
        event("agent-smb-failed", &share);
        win::run("cmd.exe", &[]);
        return;
    }
    let iso = format!("{share}\\{}", image.replace('/', "\\"));
    match win::attach_iso(&iso) {
        Ok(()) => {
            log(&format!("yard-agent: attached {iso}"));
            event("agent-iso", &image);
        }
        Err(e) => {
            log(&format!("yard-agent: could not attach {iso}: error {e}"));
            event("agent-iso-failed", &format!("error {e}"));
        }
    }
    let mut drive = None;
    for _ in 0..30 {
        drive = win::find_setup_drive();
        if drive.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // Older bootyard versions send bypass_win11 for both.
    let both = get("bypass_win11") == "1";
    if both || get("bypass_hw") == "1" {
        let key = "HKLM\\SYSTEM\\Setup\\LabConfig";
        for v in ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"] {
            win::run(
                "reg",
                &["add", key, "/v", v, "/t", "REG_DWORD", "/d", "1", "/f"],
            );
        }
        log("yard-agent: Windows 11 hardware checks bypassed (configured)");
    }
    let nro = both || get("bypass_nro") == "1";
    match drive {
        Some(d) => {
            log(&format!("yard-agent: running {d}\\setup.exe"));
            event("setup-start", &d);
            let answer = format!("{sys}\\System32\\autounattend.xml");
            let mut setup = std::process::Command::new(format!("{d}\\setup.exe"));
            if std::path::Path::new(&answer).exists() {
                log("yard-agent: unattended install (answer file from bootyard)");
                setup.arg(format!("/unattend:{answer}"));
            } else if nro {
                // BypassNRO must be set in the installed system: a minimal
                // answer file sets it in the specialize pass; Setup's own
                // screens stay as they are.
                let f = "X:\\bootyard-nro.xml";
                match std::fs::write(f, nro_answer_file()) {
                    Ok(()) => {
                        log(
                            "yard-agent: Windows 11 network/account requirement bypassed (configured)",
                        );
                        setup.arg(format!("/unattend:{f}"));
                    }
                    Err(e) => log(&format!("yard-agent: could not write {f}: {e}")),
                }
            }
            let _ = setup.status();
            event("setup-exit", &d);
        }
        None => {
            log("yard-agent: no Windows Setup media found; opening a command prompt");
            event("agent-no-setup", &image);
            let _ = std::process::Command::new("cmd.exe").status();
        }
    }
}

/// An answer file that only sets BypassNRO in the installed Windows.
fn nro_answer_file() -> String {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="specialize">
    <component name="Microsoft-Windows-Deployment" processorArchitecture="{arch}" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Path>reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
</unattend>
"#
    )
}

#[cfg(not(windows))]
fn main() {
    eprintln!("yard-agent runs inside Windows PE; build it for a Windows target");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ini() {
        let c =
            config::parse("server=10.99.0.1\r\n; comment\r\nShare = isos\r\nimage=Win/a b.iso\r\n");
        assert_eq!(c["server"], "10.99.0.1");
        assert_eq!(c["share"], "isos");
        assert_eq!(c["image"], "Win/a b.iso");
    }

    #[test]
    fn nro_file() {
        let x = nro_answer_file();
        assert!(x.contains(r"CurrentVersion\OOBE /v BypassNRO"));
        assert!(x.contains(r#"pass="specialize""#));
    }

    #[test]
    fn encodes() {
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
    }
}
