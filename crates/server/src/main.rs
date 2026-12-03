use std::net::SocketAddr;
use std::path::Path;

use anyhow::{Context, bail};
use clap::Parser;
use notekpr_server::config::{AdminClientCommand, Cli, Command, Config, LogFormat};
use notekpr_server::db;
use tracing_subscriber::EnvFilter;

fn init_logging(format: LogFormat) {
    let filter =
        EnvFilter::try_from_env("NOTEKPR_LOG").unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    match format {
        LogFormat::Json => builder.json().flatten_event(true).init(),
        LogFormat::Pretty => builder.init(),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut cli = Cli::parse();
    cli.config.normalize();
    init_logging(cli.config.log_format);
    // What the commands a deployment runs unattended (migrate, backup,
    // admin-client ensure) did goes to the log, so `--log-format json` makes it
    // JSON with a level, as log shippers read it. What a person or a script reads
    // (a token, a list) and the reports of commands run by hand are printed.
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(cli.config).await,
        Command::Migrate => {
            let path = cli.config.db_path();
            let pool = db::connect(&path).await?;
            db::migrate(&pool, &path).await?;
            tracing::info!(path = %path.display(), "database is up to date");
            Ok(())
        }
        Command::Backup { out, out_dir, keep } => {
            let path = cli.config.db_path();
            anyhow::ensure!(path.exists(), "no database at {}", path.display());
            let out = match (out, &out_dir) {
                (Some(o), _) => o,
                (None, Some(dir)) => {
                    std::fs::create_dir_all(dir)?;
                    let ts = time::OffsetDateTime::now_utc();
                    dir.join(format!(
                        "notekpr-{:04}{:02}{:02}-{:02}{:02}{:02}.db",
                        ts.year(),
                        ts.month() as u8,
                        ts.day(),
                        ts.hour(),
                        ts.minute(),
                        ts.second()
                    ))
                }
                (None, None) => bail!("pass --out FILE or --out-dir DIR"),
            };
            let pool = db::connect(&path).await?;
            db::backup_to(&pool, &out).await?;
            tracing::info!(path = %out.display(), "backup written");
            if let (Some(dir), Some(keep)) = (out_dir, keep) {
                let mut files: Vec<_> = std::fs::read_dir(&dir)?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("notekpr-") && n.ends_with(".db"))
                    })
                    .collect();
                files.sort();
                while files.len() > keep.max(1) {
                    let old = files.remove(0);
                    std::fs::remove_file(&old)?;
                    tracing::info!(path = %old.display(), "removed an old backup");
                }
            }
            Ok(())
        }
        Command::Restore { from } => restore(&cli.config, &from).await,
        Command::ExportUser { user, backup, out } => {
            export_user(&cli.config, &user, backup.as_deref(), &out).await
        }
        Command::Healthcheck => healthcheck(cli.config.listen),
        Command::AdminClient { command } => admin_client(&cli.config, command).await,
    }
}

/// `notekpr-server admin-client …`: works on the database directly (the
/// server may be running), so it also sets up an instance without
/// administrators.
async fn admin_client(config: &Config, command: AdminClientCommand) -> anyhow::Result<()> {
    use notekpr_server::admin_clients;
    let path = config.db_path();
    let pool = db::connect(&path).await?;
    db::migrate(&pool, &path).await?;
    match command {
        AdminClientCommand::Create { name, scopes } => {
            let scopes = admin_clients::parse_scopes(&scopes)?;
            let made = admin_clients::create(&pool, &name, &scopes, None).await?;
            eprintln!(
                "admin client {name} created with {}; its token (shown only now):",
                scope_list(&made.client.scopes)
            );
            println!("{}", made.token);
        }
        AdminClientCommand::Ensure {
            name,
            scopes,
            tokens_file,
        } => {
            let scopes = admin_clients::parse_scopes(&scopes)?;
            let text = if tokens_file.as_os_str() == "-" {
                std::io::read_to_string(std::io::stdin())?
            } else {
                std::fs::read_to_string(&tokens_file)
                    .with_context(|| format!("reading {}", tokens_file.display()))?
            };
            let tokens: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
                .collect();
            let r = admin_clients::ensure(&pool, &name, &scopes, &tokens).await?;
            tracing::info!(
                name,
                created = r.created,
                scopes = %scope_list(&scopes),
                tokens_added = r.added,
                tokens_removed = r.removed,
                "admin client ensured"
            );
        }
        AdminClientCommand::List => {
            for c in notekpr_server::repo::admin_clients::list(&pool).await? {
                let tokens: Vec<&str> = c.tokens.iter().map(|t| t.hint.as_str()).collect();
                println!(
                    "{}\t{}\t{}{}",
                    c.name,
                    scope_list(&c.scopes),
                    tokens.join(" "),
                    if c.managed { "\t(managed)" } else { "" }
                );
            }
        }
        AdminClientCommand::Delete { name } => {
            let Some((id, ..)) = notekpr_server::repo::admin_clients::by_name(&pool, &name).await?
            else {
                bail!("there is no admin client called {name}");
            };
            notekpr_server::repo::admin_clients::delete(&pool, &id).await?;
            println!("admin client {name} deleted");
        }
    }
    Ok(())
}

fn scope_list(scopes: &[notekpr_core::protocol::AdminScope]) -> String {
    scopes
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// Export one person's encrypted data from the live database or a backup.
async fn export_user(
    config: &Config,
    user: &str,
    backup: Option<&std::path::Path>,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    anyhow::ensure!(!out.exists(), "{} already exists", out.display());
    // A backup may be from an older version: work on a migrated copy so the
    // backup itself is never modified.
    let scratch = std::env::temp_dir().join(format!("notekpr-export-{}", db::new_id()));
    let path = match backup {
        Some(b) => {
            std::fs::create_dir_all(&scratch)?;
            let copy = scratch.join("notekpr.db");
            std::fs::copy(b, &copy).with_context(|| format!("reading {}", b.display()))?;
            copy
        }
        None => config.db_path(),
    };
    anyhow::ensure!(path.exists(), "no database at {}", path.display());
    let result = async {
        let pool = db::connect(&path).await?;
        if backup.is_some() {
            db::migrate(&pool, &path).await?;
        }
        let id = find_user(&pool, user).await?;
        let export = notekpr_server::export::user_export(
            &pool,
            &notekpr_server::blobs::Blobs::open(config, pool.clone()).await?,
            &id,
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let json = serde_json::to_vec(&export)?;
        write_private(out, &json)?;
        println!(
            "wrote {} ({} vaults, {} shared notes) for user {id}",
            out.display(),
            export.vaults.len(),
            export.shared_notes.len()
        );
        anyhow::Ok(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// A user by id, exact e-mail or exact display name (case-insensitive).
async fn find_user(pool: &db::Db, user: &str) -> anyhow::Result<String> {
    let ids = notekpr_server::repo::users::find(pool, user).await?;
    match ids.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("no user {user:?} in this database"),
        _ => bail!("{user:?} matches several users; pass the user id"),
    }
}

fn write_private(path: &std::path::Path, data: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

async fn serve(config: Config) -> anyhow::Result<()> {
    if !config.oidc_enabled() && !config.dev_mode {
        bail!(
            "no login method configured: set --oidc-issuer and --oidc-client-id \
             (NOTEKPR_OIDC_ISSUER / NOTEKPR_OIDC_CLIENT_ID), or --dev-mode for local development"
        );
    }
    if !config.feedback_url.trim().is_empty() && config.feedback_url().is_none() {
        bail!(
            "--feedback-url (NOTEKPR_FEEDBACK_URL) is an http or https address with a plain host, or empty for no Feedback link"
        );
    }
    if config.demo_resets_at.is_some() && !config.dev_mode {
        bail!("--demo-resets-at is for demos: it needs --dev-mode");
    }
    for (var, setting) in notekpr_server::config::set_but_now_settings(|v| std::env::var(v).ok()) {
        tracing::warn!(
            "{var} is no longer read: {setting} is an instance setting now, changed while the server runs in Settings → Administration or over the admin API (PATCH /api/v1/admin/settings); remove the variable"
        );
    }
    if config.adminless {
        tracing::info!(
            "admin-less: nobody signing in administers this instance; admin clients do (notekpr-server admin-client)"
        );
        if !config.admins.is_empty() {
            tracing::warn!("NOTEKPR_ADMINS is ignored on an admin-less instance");
        }
    }
    if config.dev_mode {
        // Anyone who can reach a dev-mode server can sign in as anyone:
        // refuse setups that look like they are meant to be reachable.
        let risky = [
            (
                !config.listen.ip().is_loopback(),
                "it listens on a non-loopback address",
            ),
            (
                config.public_url.starts_with("https://"),
                "its public URL is https",
            ),
            (config.oidc_enabled(), "OIDC sign-in is configured too"),
        ];
        let reasons: Vec<&str> = risky
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, r)| *r)
            .collect();
        if !reasons.is_empty() && !config.dev_mode_anywhere {
            bail!(
                "refusing to start in development mode because {}. Development mode lets anyone sign in as anyone. If this server really is reachable only by you (e.g. a container published on 127.0.0.1), add --dev-mode-anywhere (NOTEKPR_DEV_MODE_ANYWHERE=true).",
                reasons.join(" and ")
            );
        }
        tracing::warn!(
            "DEVELOPMENT MODE: anyone who can reach this server can sign in as any user name without a password"
        );
        for r in reasons {
            tracing::warn!("development mode allowed although {r}");
        }
    }
    match notekpr_server::process::raise_open_files_limit() {
        // Each connected person needs about three: a WebSocket and HTTP
        // connections.
        Some(n) if n < 8192 => tracing::warn!(
            open_files = n,
            "the open-files limit allows only about {} people connected at once; raise it (ulimit -n, or the container's nofile ulimit)",
            n / 3
        ),
        Some(n) => tracing::info!(open_files = n, "open-files limit"),
        None => {}
    }
    let tmp = std::env::temp_dir();
    if let Err(e) = notekpr_server::process::temp_dir_writable(&tmp) {
        bail!(
            "refusing to start: the temporary directory {} isn't writable ({e}). SQLite needs one (without it, saving fails now and then with \"disk I/O error\"), and so does export-user: set TMPDIR to a writable directory, or mount one at /tmp (docs/operations.md, \"A writable temporary directory\")",
            tmp.display()
        );
    }
    if !config.public_url.starts_with("https://") && !is_local_url(&config.public_url) {
        tracing::warn!(public_url = %config.public_url, "public URL is not HTTPS; terminate TLS at a reverse proxy");
    }
    let metrics = if config.metrics {
        Some(
            metrics_exporter_prometheus::PrometheusBuilder::new()
                .install_recorder()
                .context("installing metrics recorder")?,
        )
    } else {
        None
    };
    let listen = config.listen;
    let public_url = config.public_url();
    let (app, state) = notekpr_server::build(config, metrics).await?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!(%listen, %public_url, version = notekpr_core::VERSION, "notekpr server ready");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown({
        let state = state.clone();
        async move {
            shutdown_signal().await;
            // Asked before handing over: the next one stops waiting then.
            let next = state.write_lock.successor_waiting();
            if next {
                tracing::info!(
                    "shutting down: handing over to the server waiting to take over; live connections are told it's a restart"
                );
            } else {
                tracing::info!("shutting down: live connections are told it's a restart");
            }
            state.hand_off().await;
            if next {
                // Proxies take a moment to send everything to the next
                // one: meanwhile, answer what still comes here (reads; a
                // change is told to try again).
                tracing::info!(
                    "handed over; answering for {} s more while proxies move to the next server",
                    DRAIN.as_secs()
                );
                tokio::select! {
                    _ = tokio::time::sleep(DRAIN) => {}
                    _ = shutdown_signal() => {}
                }
            }
        }
    })
    .await?;
    // No new connections and every request answered; WebSockets aren't
    // among what the server waits for, so give their closes a moment.
    state
        .close_connections(std::time::Duration::from_secs(3))
        .await;
    tracing::info!("shut down cleanly");
    Ok(())
}

/// How long a server that handed over to the next one keeps answering
/// (docs/operations.md, "Updates without downtime").
const DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Minimal HTTP probe so distroless images need no curl or shell.
fn healthcheck(listen: SocketAddr) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let mut addr = listen;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let mut s = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    write!(
        s,
        "GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )?;
    let mut buf = String::new();
    s.read_to_string(&mut buf)?;
    if buf.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        bail!("not ready: {}", buf.lines().next().unwrap_or(""))
    }
}

fn is_local_url(u: &str) -> bool {
    ["http://localhost", "http://127.", "http://[::1]"]
        .iter()
        .any(|p| u.starts_with(p))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

/// Replace the live database with a verified backup, keeping the old one.
async fn restore(config: &Config, from: &Path) -> anyhow::Result<()> {
    let target = config.db_path();
    if let Some(aside) = db::restore_from(&target, from).await? {
        println!("previous database moved to {}", aside.display());
    }
    println!("restored {} -> {}", from.display(), target.display());
    Ok(())
}
