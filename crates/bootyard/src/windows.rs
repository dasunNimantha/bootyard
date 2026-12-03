//! Starting Windows Setup from WinPE.
//!
//! wimboot puts `winpeshl.ini`, `bootyard.ini` and `yard-agent.exe` into
//! `X:\\Windows\\System32`. WinPE runs the agent instead of Setup; it maps the
//! SMB share, attaches the ISO as a DVD drive and starts Setup from it.

use crate::state::Shared;

pub static AGENT_X86_64: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/dist/yard-agent.x86_64.exe"
));

pub const WINPESHL: &str = "[LaunchApps]\r\n%SYSTEMROOT%\\System32\\yard-agent.exe\r\n";

/// The agent's settings for one boot (CRLF, `key=value`). Control
/// characters are dropped (the catalog never serves such names; this is a
/// second line of defence against injecting extra settings).
pub fn agent_ini(s: &Shared, image: &str, mac: &str, password: &str) -> String {
    let clean = |v: &str| -> String { v.chars().filter(|c| !c.is_control()).collect() };
    let (image, mac) = (clean(image), clean(mac));
    let (image, mac) = (image.as_str(), mac.as_str());
    let lines = [
        format!("server={}", s.iface().addr),
        format!("http_port={}", s.cfg().http_port),
        format!("share={}", crate::smb::SHARE),
        format!("user={}", crate::smb::USER),
        format!("password={password}"),
        format!("image={}", image.replace('/', "\\")),
        format!("mac={mac}"),
        format!("bypass_hw={}", u8::from(s.cfg().windows.hw_bypass())),
        format!("bypass_nro={}", u8::from(s.cfg().windows.nro_bypass())),
    ];
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}
