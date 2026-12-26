use clap::Parser;
use promise_tracker::contract_path::{DirPath, NameMode};
use promise_tracker_store::{find_name_mode, Found, Refused, Store};
use std::path::PathBuf;
use tracing::{info, warn};

mod server;
mod static_files;
mod validation;
mod watch;

use server::{create_router, AppState};

/// A refusal as an error, for the start.
fn error(refused: Refused) -> anyhow::Error {
    match refused {
        Refused::Disk(error) => error,
        refused => anyhow::anyhow!("{}", refused),
    }
}

#[derive(Parser)]
#[command(name = "api")]
#[command(about = "REST API server for promise tracker contracts")]
struct Cli {
    /// Base directory to scan/store contracts
    #[arg(long = "base-dir", default_value = ".")]
    base_dir: PathBuf,

    /// Port to listen on
    #[arg(long, default_value = "8080")]
    port: u16,

    /// Host to bind to (use 0.0.0.0 to listen on all interfaces)
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Enable dev mode (proxy frontend requests to Trunk dev server)
    #[arg(long)]
    dev: bool,

    /// Dev server URL for frontend proxy (default: http://localhost:3000)
    #[arg(long, default_value = "http://localhost:3000")]
    dev_server_url: String,

    /// Take contract names in lowercase only, whatever the file system.
    /// Without it the server finds out, in the base directory, whether the
    /// file system tells `A.yaml` from `a.yaml`, and takes names as written
    /// only where it does
    #[arg(long = "lowercase-names")]
    lowercase_names: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();

    // Validate base directory
    if !cli.base_dir.exists() {
        anyhow::bail!("Base directory does not exist: {:?}", cli.base_dir);
    }

    if !cli.base_dir.is_dir() {
        anyhow::bail!("Base directory is not a directory: {:?}", cli.base_dir);
    }

    // The name mode, fixed here for as long as the server runs: the
    // switch's, or what the base directory's file system makes it.
    let (names, why) = if cli.lowercase_names {
        (NameMode::Lowercase, "--lowercase-names".to_string())
    } else {
        let (names, why) = find_name_mode(&cli.base_dir);
        (names, why.to_string())
    };
    let said = match names {
        NameMode::Lowercase => "lowercase",
        NameMode::AsWritten => "as written",
    };
    info!("Contract names: {} ({})", said, why);

    // Open the store and walk the base directory. The walk says nothing
    // itself: what it passed by (a link, a name the rule refuses, a
    // directory nested too deep) is said here, once each.
    info!(
        "Initializing storage from base directory: {:?}",
        cli.base_dir
    );
    let store = Store::open(&cli.base_dir, names)?;
    let walked = store.walk(&DirPath::root()).map_err(error)?;
    for passed in &walked.passed_by {
        warn!("Passing by '{}': {}", passed.path, passed.reason);
    }

    // Validate all found contracts
    let contracts = walked.contracts;
    info!("Found {} contract(s) in base directory", contracts.len());

    let mut valid_count = 0;
    let mut invalid_count = 0;

    // One run of questions for them all: each directory's listing is read
    // once, however many contracts are in it.
    let mut asking = store.asking();
    for contract_id in &contracts {
        let loaded = match asking.get(&contract_id.as_dir()) {
            Ok(Found::Contract(content)) => Ok(content),
            // Gone, or a contract no more, since the walk.
            Ok(_) => Err(anyhow::anyhow!("Contract not found: {}", contract_id)),
            Err(refused) => Err(error(refused)),
        };
        match loaded {
            Ok(content) => match validation::validate_contract(&content) {
                Ok(_) => {
                    valid_count += 1;
                }
                Err(e) => {
                    invalid_count += 1;
                    warn!("Contract {} is invalid: {}", contract_id, e);
                }
            },
            Err(e) => {
                // Not counted: a file that cannot be read cannot be served.
                warn!("Failed to load contract {}: {}", contract_id, e);
            }
        }
    }
    drop(asking);

    if invalid_count > 0 {
        warn!(
            "Found {} invalid contract(s); they are served as they are",
            invalid_count
        );
    }

    info!(
        "Serving {} contract(s), {} valid",
        valid_count + invalid_count,
        valid_count
    );

    // Create app state
    let app_state = AppState::new(store, cli.dev, cli.dev_server_url.clone())?;

    // Create router
    let app = create_router(app_state);

    // Log dev mode status
    if cli.dev {
        info!(
            "Running in DEV mode - proxying frontend to {}",
            cli.dev_server_url
        );
        info!(
            "Note: For full hot reload support, access Trunk dev server directly at {}",
            cli.dev_server_url
        );
    } else {
        info!("Running in PRODUCTION mode - serving embedded frontend");
    }

    // Start server
    let addr = format!("{}:{}", cli.host, cli.port);
    info!("Starting server on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}
