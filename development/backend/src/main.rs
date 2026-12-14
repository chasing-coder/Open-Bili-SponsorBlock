mod access;
mod admin;
mod analysis;
mod api;
mod cache;
mod db;
mod model;
mod policy;
mod runtime;
mod segments;
mod settings;
mod web;

use analysis::{training, worker};
use std::{env, net::SocketAddr, path::PathBuf};

use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = env::args_os().skip(1).peekable();
    let explicit = if arguments
        .next_if(|argument| argument == "--config")
        .is_some()
    {
        Some(PathBuf::from(
            arguments
                .next()
                .ok_or("--config requires a TOML file path")?,
        ))
    } else {
        None
    };
    let paths = runtime::Paths::discover(explicit.as_deref())?;
    let file = &paths.config;
    if let Some(command) = arguments.next() {
        if command == "admin" {
            return admin::run(file, &arguments.collect::<Vec<_>>());
        }
        return Err("unknown command".into());
    }
    if explicit.is_some() {
        std::fs::File::open(file.path())?;
    }
    let options = file.load()?;
    let database = options.database_path(file);
    let feedback_database = options.training_feedback_path(file);
    let address = match options.listen {
        Some(address) => address,
        None => env::var("SB_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:8081".into())
            .parse()?,
    };
    let (python, worker_config) = paths.inference(&options.analysis)?;
    let cache_mib: usize = match options.cache_mib {
        Some(cache_mib) => cache_mib,
        None => env::var("SB_CACHE_MIB")
            .unwrap_or_else(|_| "700".into())
            .parse()?,
    };
    let capacity = cache_mib
        .checked_mul(1024 * 1024)
        .ok_or("cache_mib is too large")?;
    let web_config = web::Config::load(python, file.clone(), options.oauth)?;
    let admin_config = admin::Config::load(options.admin)?;
    let trusted_proxy = match options.trusted_proxy_ip {
        Some(ip) => Some(ip),
        None => env::var("SB_TRUST_PROXY_IP")
            .ok()
            .map(|ip| ip.parse())
            .transpose()?,
    };
    let listener = TcpListener::bind(address).await?;
    let db = db::Db::open(&database)?;
    let feedback = training::start(db.clone(), feedback_database);
    let access = access::Access::new(db.clone(), trusted_proxy);
    let worker = worker_config.map(worker::Worker::start);
    let app = api::router(
        db,
        cache::ResultCache::new(capacity),
        worker,
        access,
        web_config,
        admin_config,
        feedback,
    )
    .merge(web::frontend::router(paths.frontend));
    println!(
        "Listening on http://{} (SQLite: {})",
        listener.local_addr()?,
        database.display()
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("failed to listen for Ctrl+C: {error}");
        }
    })
    .await?;
    Ok(())
}
