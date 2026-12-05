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
        /// One JSON object per image (for the compatibility lab): what the
        /// ISO was recognised as, and whether the boot image could be built.
        #[arg(long)]
        json: bool,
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
        Cmd::Check { config, json } => check(config, json),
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

fn check(path: PathBuf, json: bool) -> Result<(), String> {
    let cfg = Config::load(&path)?;
    if json {
        return check_json(&cfg);
    }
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

/// `check --json`: one JSON line per image (see `bootyard::compat`).
fn check_json(cfg: &Config) -> Result<(), String> {
    for line in bootyard::compat::inspect(&cfg.iso_dir) {
        println!("{line}");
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
        let shared = Arc::new(
            Shared::new(cfg, iface)
                .with_store(store.clone())
                .with_cfg_path(path),
        );
        shared.load_paused();
        let cfg = shared.cfg();
        tracing::info!(
            "bootyard {} on {} ({}), DHCP {:?}, images in {}",
            env!("CARGO_PKG_VERSION"),
            cfg.interface,
            iface.addr,
            cfg.dhcp.mode,
            cfg.iso_dir.display()
        );

        let s = shared.clone();
        tokio::spawn(bootyard::library::refresh_loop(move || s.library()));

        // The admin UI runs for the whole process; the boot services are
        // rebound when their settings change in it.
        let ui = bootyard::web::serve(shared.clone(), store);
        tokio::spawn(async move {
            if let Err(e) = ui.await {
                tracing::error!("admin UI stopped (booting continues): {e}");
            }
        });

        let (tx, mut reloads) = tokio::sync::mpsc::channel(1);
        shared.set_reloader(tx);
        let mut svc = Services::start(&shared).await?;
        loop {
            tokio::select! {
                Some((cfg, reply)) = reloads.recv() => {
                    let r = rebind(&shared, &mut svc, cfg).await;
                    if let Err(e) = &r {
                        tracing::error!("new network settings not applied: {e}");
                    }
                    let _ = reply.send(r);
                }
                e = svc.fatal.recv() => {
                    return Err(e.unwrap_or_else(|| "boot services stopped".into()));
                }
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("stopping");
                    return Ok(());
                }
            }
        }
    })
}

/// Stops the boot services and starts them with `cfg`; if that fails (a
/// port is taken, the interface has no address) the old settings are put
/// back.
async fn rebind(shared: &Arc<Shared>, svc: &mut Services, cfg: Arc<Config>) -> Result<(), String> {
    let iface = net::lookup_iface(&cfg.interface, cfg.address).map_err(|e| e.to_string())?;
    let (old_cfg, old_iface) = (shared.cfg(), shared.iface());
    svc.stop().await;
    shared.install(cfg, iface);
    match Services::start(shared).await {
        Ok(s) => {
            *svc = s;
            let c = shared.cfg();
            tracing::info!(
                "boot services restarted on {} ({}), DHCP {:?}",
                c.interface,
                iface.addr,
                c.dhcp.mode
            );
            Ok(())
        }
        Err(e) => {
            shared.install(old_cfg, old_iface);
            *svc = Services::start(shared)
                .await
                .map_err(|e2| format!("{e}; restoring the old settings failed too: {e2}"))?;
            Err(e)
        }
    }
}

/// The running boot services: DHCP, TFTP, HTTP, NBD and SMB.
struct Services {
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// A service that fails while running reports here; bootyard exits.
    fatal: tokio::sync::mpsc::Receiver<String>,
}

impl Services {
    /// Binds every port first, then starts the services: an error means
    /// nothing was started.
    async fn start(shared: &Arc<Shared>) -> Result<Services, String> {
        let cfg = shared.cfg();
        let iface = shared.iface();

        let dhcp_socks = dhcp::bind(shared).map_err(|e| format!("DHCP bind (67, 4011): {e}"))?;
        let tftp_sock = tokio::net::UdpSocket::bind((iface.addr, 69))
            .await
            .map_err(|e| format!("TFTP bind {}:69: {e}", iface.addr))?;
        // Boot services listen on the boot interface's address only: other
        // networks of a multi-homed host can't reach them.
        let http_addr = SocketAddr::from((iface.addr, cfg.http_port));
        let listener = std::net::TcpListener::bind(http_addr)
            .map_err(|e| format!("HTTP bind {http_addr}: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let nbd_addr = SocketAddr::from((iface.addr, cfg.nbd_port));
        let nbd_listener = tokio::net::TcpListener::bind(nbd_addr)
            .await
            .map_err(|e| format!("NBD bind {nbd_addr}: {e}"))?;
        // The SMB server binds its own socket: check the port is free first.
        let smb_addr = SocketAddr::from((iface.addr, cfg.windows.smb_port));
        drop(
            std::net::TcpListener::bind(smb_addr)
                .map_err(|e| format!("SMB bind {smb_addr}: {e}"))?,
        );
        let smb_password =
            bootyard::smb::password(&cfg.state_dir).map_err(|e| format!("SMB password: {e}"))?;

        let (ftx, fatal) = tokio::sync::mpsc::channel(4);
        let mut tasks = Vec::new();
        let mut spawn = |name: &'static str,
                         f: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
        >| {
            let ftx = ftx.clone();
            tasks.push(tokio::spawn(async move {
                if let Err(e) = f.await {
                    let _ = ftx.send(format!("{name}: {e}")).await;
                }
            }));
        };

        let s = shared.clone();
        spawn(
            "DHCP",
            Box::pin(async move { dhcp::run(s, dhcp_socks).await.map_err(|e| e.to_string()) }),
        );

        let s = shared.clone();
        let resolve: tftp::Resolver =
            Arc::new(move |p: &str, ip: Ipv4Addr| boot::tftp_file(&s, p, ip));
        let topts = cfg.tftp.clone();
        spawn(
            "TFTP",
            Box::pin(async move {
                tftp::serve(tftp_sock, iface.addr, resolve, topts)
                    .await
                    .map_err(|e| e.to_string())
            }),
        );

        let app = http::router(shared.clone()).into_make_service_with_connect_info::<SocketAddr>();
        // A client that stalls before sending its request headers is
        // dropped after 30 s.
        let mut http_server = axum_server::from_tcp(listener)
            .map_err(|e| format!("HTTP {http_addr}: {e}"))?
            .http1_only();
        bootyard::web::timeouts(http_server.http_builder());
        spawn(
            "HTTP",
            Box::pin(async move { http_server.serve(app).await.map_err(|e| e.to_string()) }),
        );

        let exports = Arc::new(NbdExports(shared.clone()));
        spawn(
            "NBD",
            Box::pin(async move {
                bootyard::nbd::serve(nbd_listener, exports)
                    .await
                    .map_err(|e| e.to_string())
            }),
        );

        // SMB (Windows) is not needed to boot Linux images: if it stops,
        // log it and keep booting.
        let smb_dir = cfg.iso_dir.clone();
        let smb_port = cfg.windows.smb_port;
        spawn(
            "SMB",
            Box::pin(async move {
                if let Err(e) =
                    bootyard::smb::serve(&smb_dir, iface.addr, smb_port, &smb_password).await
                {
                    tracing::error!("SMB share stopped, Windows images can't start Setup: {e}");
                }
                Ok(())
            }),
        );
        drop(spawn);
        Ok(Services { tasks, fatal })
    }

    /// Stops the services and waits until their sockets are closed.
    async fn stop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        for t in self.tasks.drain(..) {
            let _ = t.await;
        }
    }
}

/// NBD exports: the library's images, with attach events.
struct NbdExports(Arc<Shared>);

impl bootyard::nbd::Exports for NbdExports {
    fn get(&self, name: &str) -> Option<bootyard::nbd::Export> {
        bootyard::nbd::Exports::get(&*self.0.library(), name)
    }

    fn names(&self) -> Vec<String> {
        bootyard::nbd::Exports::names(&*self.0.library())
    }

    fn attached(&self, peer: SocketAddr, name: &str) {
        let ip = match peer {
            SocketAddr::V4(a) => Some(*a.ip()),
            SocketAddr::V6(_) => None,
        };
        self.0.event(None, ip, "nbd-attach", name.to_string());
    }
}
