//! bootyard: network boot server.
#![forbid(unsafe_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use bootyard::config::{self, Config};
use bootyard::state::Shared;
use bootyard::store::Store;
use bootyard::{boot, dhcp, http, net, tftp};

#[derive(Parser)]
#[command(
    version,
    about = "Network-boot any ISO: BIOS, UEFI, ARM64, Secure Boot"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the DHCP, TFTP and HTTP services.
    Serve {
        #[arg(long, default_value = config::DEFAULT_PATH)]
        config: PathBuf,
    },
    /// Check the configuration and list the images found.
    Check {
        #[arg(long, default_value = config::DEFAULT_PATH)]
        config: PathBuf,
    },
    /// Remove the admin UI account (machines and events are kept); the
    /// next start makes a new setup token.
    ResetAdmin {
        #[arg(long, default_value = config::DEFAULT_PATH)]
        config: PathBuf,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("BOOTYARD_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Serve { config } => serve(config),
        Cmd::Check { config } => check(config),
        Cmd::ResetAdmin { config } => reset_admin(config),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bootyard: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check(path: PathBuf) -> Result<(), String> {
    let cfg = Config::load(&path)?;
    let iface = net::lookup_iface(&cfg.interface, cfg.address).map_err(|e| e.to_string())?;
    println!(
        "interface {} ({}/{}), DHCP {:?}",
        cfg.interface, iface.addr, iface.netmask, cfg.dhcp.mode
    );
    let lib = bootyard::library::Library::new(
        cfg.iso_dir.clone(),
        std::sync::Arc::new(|_: &str, _: &bootyard::iso::Analysis| Vec::new()),
    );
    let items = lib.items();
    println!("{} image(s) in {}:", items.len(), cfg.iso_dir.display());
    for i in &items {
        let what = match &i.status {
            bootyard::library::Status::Ready(r) => r.analysis.summary(),
            bootyard::library::Status::Copying => "still being copied".into(),
            bootyard::library::Status::Failed(e) => format!("not usable: {e}"),
        };
        println!("  {}  ({})", i.image.rel, what);
    }
    Ok(())
}

fn open_store(cfg: &Config) -> Result<Arc<Store>, String> {
    std::fs::create_dir_all(&cfg.state_dir)
        .map_err(|e| format!("{}: {e}", cfg.state_dir.display()))?;
    let path = cfg.state_dir.join("bootyard.db");
    Store::open(&path)
        .map(Arc::new)
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn reset_admin(path: PathBuf) -> Result<(), String> {
    let cfg = Config::load(&path)?;
    let store = open_store(&cfg)?;
    store.reset_admin().map_err(|e| e.to_string())?;
    drop(store);
    let token = bootyard::web::setup_token_path(&cfg.state_dir);
    let _ = std::fs::remove_file(&token);
    println!(
        "Admin account removed (machines and events are kept). Restart bootyard; the new setup token will be in {}.",
        token.display()
    );
    Ok(())
}

fn serve(path: PathBuf) -> Result<(), String> {
    let cfg = Config::load(&path)?;
    let iface = net::lookup_iface(&cfg.interface, cfg.address).map_err(|e| e.to_string())?;
    let store = open_store(&cfg)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let shared = Arc::new(Shared::new(cfg, iface).with_store(store.clone()));
        tracing::info!(
            "bootyard {} on {} ({}), DHCP {:?}, images in {}",
            env!("CARGO_PKG_VERSION"),
            shared.cfg.interface,
            iface.addr,
            shared.cfg.dhcp.mode,
            shared.cfg.iso_dir.display()
        );

        tokio::spawn(bootyard::library::refresh_loop(shared.library.clone()));

        let tftp_sock = tokio::net::UdpSocket::bind((iface.addr, 69))
            .await
            .map_err(|e| format!("TFTP bind {}:69: {e}", iface.addr))?;
        let s = shared.clone();
        let resolve: tftp::Resolver =
            Arc::new(move |p: &str, ip: Ipv4Addr| boot::tftp_file(&s, p, ip));
        let tftp_task = tftp::serve(tftp_sock, iface.addr, resolve);

        // Boot services listen on the boot interface's address only: other
        // networks of a multi-homed host can't reach them.
        let http_addr = SocketAddr::from((iface.addr, shared.cfg.http_port));
        let listener = std::net::TcpListener::bind(http_addr)
            .map_err(|e| format!("HTTP bind {http_addr}: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let app = http::router(shared.clone()).into_make_service_with_connect_info::<SocketAddr>();
        // A client that stalls before sending its request headers is
        // dropped after 30 s.
        let mut http_server = axum_server::from_tcp(listener)
            .map_err(|e| format!("HTTP {http_addr}: {e}"))?
            .http1_only();
        bootyard::web::timeouts(http_server.http_builder());
        let http_task = async move { http_server.serve(app).await };

        let nbd_addr = SocketAddr::from((iface.addr, shared.cfg.nbd_port));
        let nbd_listener = tokio::net::TcpListener::bind(nbd_addr)
            .await
            .map_err(|e| format!("NBD bind {nbd_addr}: {e}"))?;
        let nbd_task = bootyard::nbd::serve(nbd_listener, Arc::new(NbdExports(shared.clone())));

        let smb_password = bootyard::smb::password(&shared.cfg.state_dir)
            .map_err(|e| format!("SMB password: {e}"))?;
        let smb_dir = shared.cfg.iso_dir.clone();
        let smb_port = shared.cfg.windows.smb_port;
        // SMB (Windows) and the admin UI are not needed to boot Linux images:
        // if they fail (a port already taken), log it and keep booting.
        let smb_ip = iface.addr;
        let smb_task = async move {
            if let Err(e) = bootyard::smb::serve(&smb_dir, smb_ip, smb_port, &smb_password).await {
                tracing::error!("SMB share stopped, Windows images can't start Setup: {e}");
            }
            std::future::pending::<()>().await
        };

        let ui = bootyard::web::serve(shared.clone(), store);
        let ui_task = async move {
            if let Err(e) = ui.await {
                tracing::error!("admin UI stopped (booting continues): {e}");
            }
            std::future::pending::<()>().await
        };

        let dhcp_task = dhcp::run(shared.clone());
        tokio::select! {
            r = dhcp_task => r.map_err(|e| format!("DHCP: {e}")),
            r = tftp_task => r.map_err(|e| format!("TFTP: {e}")),
            r = http_task => r.map_err(|e| format!("HTTP: {e}")),
            r = nbd_task => r.map_err(|e| format!("NBD: {e}")),
            _ = smb_task => Ok(()),
            _ = ui_task => Ok(()),
            _ = tokio::signal::ctrl_c() => { tracing::info!("stopping"); Ok(()) }
        }
    })
}

/// NBD exports: the library's images, with attach events.
struct NbdExports(Arc<Shared>);

impl bootyard::nbd::Exports for NbdExports {
    fn get(&self, name: &str) -> Option<bootyard::nbd::Export> {
        bootyard::nbd::Exports::get(&*self.0.library, name)
    }

    fn names(&self) -> Vec<String> {
        bootyard::nbd::Exports::names(&*self.0.library)
    }

    fn attached(&self, peer: SocketAddr, name: &str) {
        let ip = match peer {
            SocketAddr::V4(a) => Some(*a.ip()),
            SocketAddr::V6(_) => None,
        };
        self.0.event(None, ip, "nbd-attach", name.to_string());
    }
}
