//! bootyard: network-boot any ISO over PXE on BIOS, UEFI and ARM64 machines,
//! with Secure Boot.
#![forbid(unsafe_code)]

pub mod arch;
pub mod assets;
pub mod boot;
pub mod catalog;
pub mod compat;
pub mod config;
pub mod config_edit;
pub mod cpio;
pub mod dhcp;
pub mod hook;
pub mod http;
pub mod iso;
pub mod library;
pub mod menu;
pub mod nbd;
pub mod net;
pub mod smb;
pub mod state;
pub mod store;
pub mod tftp;
pub mod viso;
pub mod web;
pub mod windows;
