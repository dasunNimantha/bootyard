# Component choices

Criteria, in order:
1. **Compatibility with real clients:** PXE ROMs, OVMF/AAVMF, iPXE, WinPE, Linux initrds.
2. Correctness and standards coverage.
3. Maintenance and adoption.
4. License (GPL-3.0-or-later compatible).
5. Works in a static musl build and unprivileged.

Everything that talks to firmware is checked against real clients in the pve test bed, not just unit tests.

| Area | Choice | Why / alternatives rejected |
|---|---|---|
| Async runtime | tokio | Everything else (axum, hyper, smb-server) is tokio-based. async-tftp's smol runtime would add a second reactor. |
| DHCPv4/v6 parsing | **dhcproto 0.15** (decode only) | 1.1M downloads, used by dora. It also tolerates malformed client packets, which PXE ROMs send. |
| DHCP replies | **own encoder** | dhcproto sorts options by number, doesn't pad to the 300-byte BOOTP minimum, and has no option overload. Our replies: Message Type first, padded to 300, at most the client's maximum size (option 57), and option 67 only when asked for (otherwise the `file` field, which old BIOS ROMs read). Layout found by testing on OVMF with Secure Boot (2026-12-03): 53, 54, 51, 58, 59, 1, 28, 3, 6, 15 (dnsmasq's order), then 60/97/43 for PXE clients, **option 67 last**. With 67 right after 51, as dnsmasq sends it, OVMF accepts bootyard's offer but declines the lease ("Lease is denied upon entering bound"). dnsmasq's own replies in that order do boot, so the trigger involves more than the layout and isn't fully understood. Covered by the pve test matrix. |
| Per-interface sockets | **nix** (IP_PKTINFO in recvmsg/sendmsg) | Picks the interface without SO_BINDTODEVICE, which needs CAP_NET_RAW. socket2 has no cmsg helpers. |
| TFTP | **own read-only server** on tokio | We need virtual files per client (shim always asks for `/ipxe.efi`; we answer per architecture). We also need the firmware quirks right: tsize probe then ERROR 8, blksize clamped to MTU, block-number rollover, duplicate-ACK handling, windowsize (RFC 7440). async-tftp: smol runtime, no server windowsize. tftpd: thread-per-transfer and real files only. Tested against OVMF, SeaBIOS + iPXE ROM, tftp-hpa, atftp and curl. |
| HTTP | axum 0.8 + hyper, own Range handling (`http-range-header`) | Range on virtual ISOs (overlays) can't use tower-http's ServeFile. iPXE, OVMF HTTP Boot and wimboot only need single ranges. |
| ISO 9660 / Joliet / RR / El Torito / UDF | **hadris-iso / hadris-udf =3.0.0-rc.4**, behind our own `iso` module | The only maintained crates that expose directory-record and extent locations (`records()` / `extents()`), which we need to repoint an initrd. Spike S2 read all 7 test ISOs. Pinned exactly because it's an rc. cdfs and iso9660 are incomplete. |
| squashfs (NIC modules from live ISOs) | backhand | 560k downloads, pure Rust, all squashfs compressors. |
| cpio (initrd hook archive) | **own newc writer** (`cpio.rs`, ~60 lines) | The format is fixed and tiny; GNU cpio extracts our output in the tests (files, modes, symlinks). Avoids a dependency for one function. |
| Compression | flate2 (miniz_oxide), lzma-rust2, ruzstd, lz4_flex | Pure Rust, static-musl friendly, all widely used. |
| SMB 3.1.1 for WinPE | **fork of smb-server 0.12 (MIT) in the workspace**, read-only backend over the ISO's UDF tree | Spike S3: WinPE needs SMB 3.1.1 + signing + a real user. Tested 2026-12-03 against Windows 11 24H2 WinPE: Samba works first try; smb-server negotiates 3.1.1, NTLM and signing correctly, but dropped the first 11 connections and `setup.exe` exited at once (some info classes answered "not supported"). We fork it rather than start from scratch, and fix the gaps against a Samba capture of the same session as the reference. |
| NBD (Linux root) | own server (newstyle, fixed, read-only, structured replies optional) | The protocol is small. `nbd` is sync and stale; tokio-nbd is GPL but minimal. Tested against nbd-client and the kernel's nbd.ko. |
| iSCSI (optional transport) | iscsi-target 1.0 evaluated later | Not needed for Windows (S3). |
| Boot loaders | upstream iPXE 2.0.0 + wimboot 2.9.0, Microsoft-signed, pinned sha256 | No fork: Secure Boot with no MOK (S1). |
| Config / storage / UI | toml, rusqlite (bundled), askama + htmx, rustls via axum-server | Same proven stack as stashd and cubbyd. |

## Secure Boot and unsigned ISOs

Some distributions ship UEFI loaders without an Authenticode signature (in
the test set: Kali installer, Manjaro, SystemRescue). Firmware with Secure
Boot on refuses them ("Security Policy Violation"), from USB too. bootyard
reads each ISO's `\EFI\BOOT\BOOT*.EFI` (path matched case-insensitively:
distros use BOOTX64.EFI, bootx64.efi and BOOTx64.EFI) and checks for a
certificate table. The menu request reports the client's Secure Boot state
from iPXE (`${efi/SecureBoot:hex}`), and on Secure Boot clients unsigned
images are listed as "needs Secure Boot off" instead of failing at boot.
