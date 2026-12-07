// SPDX-License-Identifier: AGPL-3.0-or-later
//! `rgs-server` command line.

use rgs_server::config::Config;
use rgs_server::util::{Clock, SystemClock};
use rgs_server::{api, auth, build_state, db, maintenance, storage};
use std::fs::File;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

const USAGE: &str = "\
RetroGameSync server

USAGE:
    rgs-server [--config <file>] <command> [args]

COMMANDS:
    serve                         Run the server (default)
    user-add <name> [--admin]     Create a user; password from RGS_PASSWORD or stdin
    backup-db <dest.sqlite>       Consistent copy of the metadata database (server may run)
    restore-db <src.sqlite>       Replace the metadata database (server must be stopped)
    verify                        Re-hash every stored blob and report missing or corrupt ones
    cleanup                       Run retention, purge and blob GC once (server must be stopped)
    export <name> <dest.tar>      Export one user's saves in the open format
    check-config                  Validate the configuration and print the effective values
    healthcheck                   Exit 0 if the local server answers /healthz with 200 (for Docker)

ENVIRONMENT:
    RGS_CONFIG, RGS_BIND, RGS_DATA_DIR, RGS_COOKIE_SECURE
    RGS_INITIAL_ADMIN_USER / RGS_INITIAL_ADMIN_PASSWORD   create the first admin if no user exists
    RGS_LOG_FORMAT=json|text, RUST_LOG=info
";

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if std::env::var("RGS_LOG_FORMAT").as_deref() == Ok("json") {
        tracing_subscriber::fmt().json().with_env_filter(filter).init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

fn main() -> ExitCode {
    init_logging();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path: Option<PathBuf> = None;
    if let Some(i) = args.iter().position(|a| a == "--config") {
        if i + 1 >= args.len() {
            eprintln!("--config needs a file");
            return ExitCode::from(2);
        }
        config_path = Some(PathBuf::from(args.remove(i + 1)));
        args.remove(i);
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let cfg = match Config::load(config_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let cmd = args.first().map(String::as_str).unwrap_or("serve");
    let result = rt.block_on(async {
        match cmd {
            "serve" => serve(cfg).await,
            "user-add" => user_add(cfg, &args[1..]).await,
            "backup-db" => backup_db(cfg, args.get(1)),
            "restore-db" => restore_db(cfg, args.get(1)),
            "verify" => verify(cfg).await,
            "cleanup" => cleanup(cfg).await,
            "export" => export(cfg, args.get(1), args.get(2)).await,
            "healthcheck" => healthcheck(&cfg),
            "check-config" => {
                println!("{cfg:#?}");
                Ok(())
            }
            other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            tracing::error!(error = %e, command = cmd, "command failed");
            ExitCode::FAILURE
        }
    }
}

/// Exclusive lock on the data directory: one server per data directory, and `restore-db` refuses
/// to run while a server holds it.
fn lock_data_dir(cfg: &Config) -> Result<File, String> {
    std::fs::create_dir_all(&cfg.data_dir).map_err(|e| format!("cannot create {}: {e}", cfg.data_dir.display()))?;
    let path = cfg.data_dir.join("server.lock");
    let f = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    f.try_lock().map_err(|_| format!("{} is locked: is another rgs-server running on this data directory?", cfg.data_dir.display()))?;
    Ok(f)
}

fn state(cfg: Config) -> Result<rgs_server::state::AppState, String> {
    build_state(cfg, Arc::new(SystemClock)).map_err(|e| e.to_string())
}

async fn serve(cfg: Config) -> Result<(), String> {
    let _lock = lock_data_dir(&cfg)?;
    if !cfg.security.cookie_secure {
        tracing::warn!("cookie_secure is off: only acceptable for local testing over plain HTTP");
    }
    let bind = cfg.bind.clone();
    rgs_server::sweep_tmp(&cfg.tmp_path());
    let st = state(cfg)?;
    bootstrap_admin(&st).await?;
    maintenance::spawn_background(st.clone());
    let listener = tokio::net::TcpListener::bind(&bind).await.map_err(|e| format!("cannot listen on {bind}: {e}"))?;
    tracing::info!(%bind, storage = st.store.name(), "rgs-server listening (put a TLS reverse proxy in front)");
    axum::serve(listener, api::router(st))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
        })
        .await
        .map_err(|e| format!("server error: {e}"))
}

async fn bootstrap_admin(st: &rgs_server::state::AppState) -> Result<(), String> {
    let count: i64 = st.db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))).map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    if count > 0 {
        return Ok(());
    }
    match (std::env::var("RGS_INITIAL_ADMIN_USER"), std::env::var("RGS_INITIAL_ADMIN_PASSWORD")) {
        (Ok(name), Ok(pw)) => {
            create_user(st, &name, &pw, true).await?;
            tracing::info!(username = %name, "initial admin created; remove RGS_INITIAL_ADMIN_PASSWORD from the environment now");
        }
        _ => tracing::warn!("no users yet: run `rgs-server user-add <name> --admin` or set RGS_INITIAL_ADMIN_USER and RGS_INITIAL_ADMIN_PASSWORD"),
    }
    Ok(())
}

async fn create_user(st: &rgs_server::state::AppState, name: &str, password: &str, admin: bool) -> Result<(), String> {
    auth::check_username(name).map_err(|e| e.to_string())?;
    auth::check_password_policy(password).map_err(|e| e.to_string())?;
    let hash = auth::hash_password(password).map_err(|e| e.to_string())?;
    let role = if admin { rgs_protocol::api::Role::Admin } else { rgs_protocol::api::Role::Member };
    let now = st.now();
    let name = name.to_string();
    st.db.call(move |c| api::accounts::create_user(c, now, &name, &hash, role)).await.map(|_| ()).map_err(|e| e.to_string())
}

async fn user_add(cfg: Config, args: &[String]) -> Result<(), String> {
    let name = args.first().ok_or("usage: user-add <name> [--admin]")?;
    let admin = args.iter().any(|a| a == "--admin");
    let password = match std::env::var("RGS_PASSWORD") {
        Ok(p) => p,
        Err(_) => {
            eprintln!("Password for {name} (input is not hidden; prefer RGS_PASSWORD):");
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
            line.trim_end_matches(['\r', '\n']).to_string()
        }
    };
    let st = state(cfg)?;
    create_user(&st, name, &password, admin).await?;
    println!("user {name} created{}", if admin { " (admin)" } else { "" });
    Ok(())
}

fn backup_db(cfg: Config, dest: Option<&String>) -> Result<(), String> {
    let dest = dest.ok_or("usage: backup-db <dest.sqlite>")?;
    let conn = rusqlite::Connection::open(cfg.db_path()).map_err(|e| e.to_string())?;
    db::backup_to(&conn, Path::new(dest)).map_err(|e| e.to_string())?;
    let v = db::verify_backup(Path::new(dest)).map_err(|e| e.to_string())?;
    println!("metadata backup written to {dest} (schema v{v}). Back up the blob directory {} as well.", cfg.blob_path().display());
    Ok(())
}

fn restore_db(cfg: Config, src: Option<&String>) -> Result<(), String> {
    let src = Path::new(src.ok_or("usage: restore-db <src.sqlite>")?);
    let _lock = lock_data_dir(&cfg)?;
    let v = db::verify_backup(src).map_err(|e| format!("refusing to restore {}: {e}", src.display()))?;
    let db_path = cfg.db_path();
    let now = SystemClock.now();
    if db_path.exists() {
        let conn = rusqlite::Connection::open(&db_path).map_err(|e| e.to_string())?;
        let keep = db::backup_file_name(&cfg.backup_path(), "before-restore", now);
        db::backup_to(&conn, &keep).map_err(|e| e.to_string())?;
        drop(conn);
        println!("current database saved to {}", keep.display());
    }
    let staged = db_path.with_extension("sqlite.restore");
    std::fs::copy(src, &staged).map_err(|e| e.to_string())?;
    File::open(&staged).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    // The WAL of the old database must not be replayed onto the restored file.
    for ext in ["sqlite-wal", "sqlite-shm"] {
        let p = db_path.with_extension(ext);
        if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("cannot remove {}: {e}", p.display()))?;
        }
    }
    std::fs::rename(&staged, &db_path).map_err(|e| e.to_string())?;
    // Migrates if the backup is from an older release (with its own pre-migration backup).
    db::Db::open(&db_path, &cfg.backup_path(), now).map_err(|e| e.to_string())?;
    println!("restored {} (schema v{v}). Run `rgs-server verify` to check that every blob is present.", src.display());
    Ok(())
}

async fn verify(cfg: Config) -> Result<(), String> {
    let st = state(cfg)?;
    let hashes: Vec<String> = st
        .db
        .with_conn(|c| -> rusqlite::Result<Vec<String>> { c.prepare("SELECT sha256 FROM blobs ORDER BY sha256")?.query_map([], |r| r.get(0))?.collect() })
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let (mut ok, mut bad) = (0u64, 0u64);
    for h in &hashes {
        let Some(hash) = rgs_protocol::Sha256Hex::parse(h) else {
            bad += 1;
            continue;
        };
        match storage::read_verified(st.store.as_ref(), &hash).await {
            Ok(_) => ok += 1,
            Err(e) => {
                bad += 1;
                println!("PROBLEM {h}: {e}");
            }
        }
    }
    println!("{ok} blobs ok, {bad} missing or corrupt");
    if bad > 0 {
        Err("some blobs are missing or corrupt; restore them from your blob backup".into())
    } else {
        Ok(())
    }
}

async fn cleanup(cfg: Config) -> Result<(), String> {
    // Blob garbage collection must not race with uploads of a running server.
    let _lock = lock_data_dir(&cfg).map_err(|e| format!("{e} (a running server cleans up on its own every cleanup_interval_secs)"))?;
    let st = state(cfg)?;
    let r = maintenance::run_cleanup(&st).await.map_err(|e| e.to_string())?;
    println!("soft-deleted {} versions, purged {}, removed {} blobs", r.soft_deleted, r.purged, r.blobs_removed);
    Ok(())
}

async fn export(cfg: Config, name: Option<&String>, dest: Option<&String>) -> Result<(), String> {
    let (name, dest) = match (name, dest) {
        (Some(n), Some(d)) => (n.clone(), PathBuf::from(d)),
        _ => return Err("usage: export <username> <dest.tar>".into()),
    };
    let st = state(cfg)?;
    let n2 = name.clone();
    let uid: i64 = st
        .db
        .with_conn(move |c| c.query_row("SELECT id FROM users WHERE username = ?1", [n2], |r| r.get(0)))
        .map_err(|e| e.to_string())?
        .map_err(|_| format!("no user named {name}"))?;
    rgs_server::export::write_export(&st, uid, &dest).await.map_err(|e| e.to_string())?;
    println!("exported {name} to {}", dest.display());
    Ok(())
}

/// Minimal HTTP probe of the local server (the container image has no curl).
fn healthcheck(cfg: &Config) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    let mut addr: SocketAddr = cfg.bind.parse().map_err(|e| format!("bind address {:?}: {e}", cfg.bind))?;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let timeout = std::time::Duration::from_secs(3);
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("cannot connect to {addr}: {e}"))?;
    s.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    s.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n").map_err(|e| e.to_string())?;
    let mut buf = [0u8; 64];
    let n = s.read(&mut buf).map_err(|e| e.to_string())?;
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(format!("unhealthy: {}", head.lines().next().unwrap_or("")))
    }
}
