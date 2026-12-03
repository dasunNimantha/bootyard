//! Starting Windows Setup from WinPE.
//!
//! wimboot puts `winpeshl.ini` and `bootyard.cmd` into `X:\\Windows\\System32`,
//! and WinPE runs the script instead of Setup. The script starts the network,
//! maps the ISO's files over SMB and runs `setup.exe` from there.

use crate::state::Shared;

/// The start script, with CRLF line ends.
pub fn start_script(_s: &Shared, image: &str) -> String {
    // Development stand-in until bootyard's own SMB server: BOOTYARD_DEV_SMB
    // is "\\\\host\\share user password".
    let dev = std::env::var("BOOTYARD_DEV_SMB").unwrap_or_default();
    let mut parts = dev.split_whitespace();
    // Forward slashes accepted (systemd mangles backslashes).
    let share = parts.next().unwrap_or("").replace('/', "\\");
    let user = parts.next().unwrap_or("");
    let pass = parts.next().unwrap_or("");
    let lines = [
        "@echo off".to_string(),
        "title bootyard".to_string(),
        format!(
            "echo bootyard: starting Windows Setup from {}",
            image.replace('%', "%%")
        ),
        "wpeinit".to_string(),
        ":retry".to_string(),
        format!("net use Z: {share} {pass} /user:{user} >nul 2>&1"),
        "if errorlevel 1 (echo waiting for the network... & ping -n 3 127.0.0.1 >nul & goto retry)"
            .to_string(),
        "Z:\\setup.exe".to_string(),
        "cmd".to_string(),
    ];
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}
