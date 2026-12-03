# bootyard

**Network-boot any ISO.** Put ISO files in a folder; bootyard boots them over
the network on BIOS, UEFI and ARM64 machines, with Secure Boot on: Linux live
systems and installers, and Windows Setup.

Work in progress (pre-0.1). Design notes: [docs/spikes.md](docs/spikes.md).

- Open source (GPL-3.0-or-later), no encrypted blobs: the boot loaders are
  upstream iPXE and wimboot binaries, Microsoft-signed, pinned by sha256.
- Runs unprivileged: one static binary that only needs to bind low ports.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
