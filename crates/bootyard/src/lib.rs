//! bootyard: network-boot any ISO over PXE on BIOS, UEFI and ARM64 machines,
//! with Secure Boot.
#![forbid(unsafe_code)]

pub mod arch;
pub mod assets;
pub mod boot;
pub mod catalog;
pub mod config;
pub mod dhcp;
pub mod http;
pub mod menu;
pub mod net;
pub mod state;
pub mod tftp;
