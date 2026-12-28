//! `porthole`: the Home Assistant companion agent for Linux, and its CLI.
//!
//! - `porthole login`: sign in to HA in a browser and register this machine (`login`).
//! - `porthole logout`: end the sign-in and forget the registration (`logout`).
//! - `porthole sensors`: this machine's sensors and their values, read locally (`sensors`).
//! - `porthole notify-test`, `call`, `state`: HA from a terminal, signed in as this machine (`cli`).
//! - `porthole run`: the agent, normally started by the systemd user unit `porthole.service` (`agent`).
//! - `porthole status`: the version, the config, this machine as HA sees it, and whether HA answers.

mod addresses;
mod agent;
mod cli;
mod commands;
mod desktop;
mod login;
mod logout;
mod notification;
mod push;
mod quick;
mod registration;
mod sensors;
mod service;
mod status;
mod store;
mod tray;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use porthole_core::ha::auth::DEFAULT_CALLBACK_PORT;
use porthole_core::paths::Paths;

#[derive(Parser)]
#[command(name = "porthole", version = porthole_core::VERSION, about = "Home Assistant companion for Linux")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to Home Assistant and register this machine as a device.
    Login {
        /// Home Assistant's address, such as https://ha.example.com (default: config.toml's, else it asks).
        #[arg(long)]
        server: Option<String>,
        /// The local port the sign-in comes back to (forward it with `ssh -L` from another computer).
        #[arg(long, default_value_t = DEFAULT_CALLBACK_PORT)]
        port: u16,
        /// Register again even though this machine already is (then delete the old device in HA).
        #[arg(long)]
        force: bool,
        /// Only print the sign-in link; don't open a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Sign out of Home Assistant and forget the registration (the device stays in HA until deleted there).
    Logout,
    /// Run the agent (what porthole.service starts).
    Run,
    /// List the sensors this machine has and their values now (read here; nothing is sent).
    Sensors,
    /// Ask Home Assistant to send this machine a test notification (needs the agent running).
    NotifyTest,
    /// Call a Home Assistant service, e.g. `porthole call light.toggle '{"entity_id": "light.kitchen"}'`.
    Call {
        /// domain.service
        service: String,
        /// The service's data, a JSON object.
        data: Option<String>,
    },
    /// Show an entity's state and attributes, e.g. `porthole state sensor.office_temperature`.
    State { entity_id: String },
    /// Show the version, the config, this device and whether Home Assistant answers.
    Status {
        /// Don't contact Home Assistant.
        #[arg(long)]
        offline: bool,
    },
}

fn main() -> std::process::ExitCode {
    match real_main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            // One line with its causes, worded for people; no backtrace.
            eprintln!("porthole: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_env()
        .context("neither $HOME nor $XDG_CONFIG_HOME and $XDG_STATE_HOME are set")?;
    if matches!(cli.command, Command::Run) {
        // The journal adds its own timestamps; under a terminal, RUST_LOG=debug shows more.
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "info".into()),
            )
            .without_time()
            .with_writer(std::io::stderr)
            // Colours only for a terminal: under systemd they'd land in the journal as escape codes.
            .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
            .init();
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("can't start the async runtime")?;
    runtime.block_on(async {
        match cli.command {
            Command::Run => agent::run(&paths).await,
            Command::Login {
                server,
                port,
                force,
                no_browser,
            } => {
                let config = addresses::load(&paths)?;
                let options = login::Options {
                    server,
                    port,
                    force,
                    open_browser: !no_browser,
                };
                login::login(&paths, &config, options).await
            }
            Command::NotifyTest => {
                let config = addresses::load(&paths)?;
                cli::notify_test(&paths, &config).await
            }
            Command::Call { service, data } => {
                let config = addresses::load(&paths)?;
                cli::call(&paths, &config, &service, data.as_deref()).await
            }
            Command::State { entity_id } => {
                let config = addresses::load(&paths)?;
                cli::state(&paths, &config, &entity_id).await
            }
            Command::Sensors => {
                let config = addresses::load(&paths)?;
                print!("{}", sensors::list(&config).await);
                Ok(())
            }
            Command::Logout => {
                let config = addresses::load(&paths)?;
                logout::logout(&paths, &config).await
            }
            Command::Status { offline } => {
                let config = addresses::load(&paths)?;
                let status = status::Status::gather(&paths, &config, !offline).await;
                print!("{}", status::render(&status));
                Ok(())
            }
        }
    })
}
