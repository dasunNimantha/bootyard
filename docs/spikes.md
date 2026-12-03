# Slice 0 spikes (2026-12-03, Proxmox test bed: isolated bridge vmbr9)

Test VM: q35, OVMF with Secure Boot on and Microsoft keys enrolled
(`pre-enrolled-keys=1`, 2023 certs), vTPM 2.0. Server stand-ins: dnsmasq
(DHCP/TFTP), nginx (HTTP Range), tgt (iSCSI), Samba (SMB).

## S1: Secure Boot chain and HTTP sanboot: works
- DHCP filename `x86_64-sb/snponly-shim.efi` (iPXE v2.0.0, Microsoft-signed
  shim) runs under Secure Boot. **The shim then fetches `ipxe.efi` from the
  TFTP root, not from its own directory**, so bootyard's TFTP server serves
  the right second stage per client architecture under that fixed name.
- Signed iPXE 2.0 chains to an HTTP script. **An empty `204` reply to
  `imgfetch` makes iPXE wait forever**: progress endpoints answer `200` with
  a small body.
- `sanboot` of the 6.5 GB Ubuntu 26.04 ISO over HTTP Range (284 requests,
  >4 GB offsets fine) boots the ISO's own signed shim → GRUB → kernel under
  Secure Boot. The kernel then waits for its live medium (casper), which is
  the job of the initrd hook (slice 3).
- `${net0/busloc}` is available in scripts (PCI bus location) for picking
  NIC modules.

## S2: ISO parsing with hadris-iso / hadris-udf 3.0.0-rc.4: works
- All 6 Linux ISOs mount in ~30 ms (Rock Ridge, Joliet, Primary trees and
  El Torito). `extents()` gives each file's data location and `records()`
  its directory record location in every tree, which is what the
  virtual-ISO engine needs to repoint an initrd. Rock Ridge and Primary
  share records; Joliet has its own, so two records per file to patch.
- The Windows ISO has only a Primary ISO 9660 tree (8.3 stubs) plus UDF;
  hadris-udf reads `/sources/boot.wim`, `/bootmgr`, `/efi/boot/bootx64.efi`.

## S3: Windows Setup media: iSCSI via iBFT fails, SMB works
- Signed wimboot 2.9 loads BCD, boot.sdi and boot.wim over HTTP under Secure
  Boot; Windows 11 Setup starts.
- With an iSCSI CD (tgt) attached by `sanhook`, Setup's WinPE never brings
  up networking (no DHCP, no iSCSI login) and shows "A media driver your
  computer needs is missing". Not usable without an agent.
- Injecting `winpeshl.ini` + a script through wimboot: `wpeinit`, then
  `net use Z: \\server\share` (SMB 3.1.1, signing mandatory, user + password,
  AES-128-GMAC) and `Z:\setup.exe` → Setup runs from the share (language
  page, no driver prompt). Samba needed `acl allow execute always`.
- **Decision: Windows media is served over SMB 3.1.1** (read-only,
  authenticated with per-boot credentials, signed), straight from the ISO's
  UDF tree, by bootyard itself. iSCSI stays as an optional transport.
- WinPE has no virtio-net driver: VMs must use e1000e (or we inject
  drivers later). Real hardware with inbox NIC drivers is fine.
