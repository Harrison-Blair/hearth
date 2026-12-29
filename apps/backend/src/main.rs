//! Command line of the hearth server.

use std::error::Error;
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use hearth_backend::config::{self, CONFIG_PATH};
use hearth_backend::devices::{DEVICES_PATH, DeviceStore};
use hearth_backend::llm::LlmClient;
use hearth_backend::server::Server;
use hearth_config::Environment;
use tokio::signal::unix::{SignalKind, signal};

/// The hearth server
#[derive(Parser)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the WebSocket server
    Serve,
    /// Register a device and print its token once
    AddDevice {
        #[arg(value_name = "ID")]
        device_id: String,
    },
    /// Remove a registered device
    RemoveDevice {
        #[arg(value_name = "ID")]
        device_id: String,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Arguments::parse().command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hearth-backend: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<(), Box<dyn Error>> {
    let devices = DeviceStore::new(DEVICES_PATH);
    match command {
        Command::Serve => serve(devices).await?,
        Command::AddDevice { device_id } => println!("{}", devices.add(&device_id)?),
        Command::RemoveDevice { device_id } => devices.remove(&device_id)?,
    }
    Ok(())
}

async fn serve(devices: DeviceStore) -> Result<(), Box<dyn Error>> {
    let environment = Environment::read(Path::new(".env"))?;
    let config = config::load(Path::new(CONFIG_PATH), &environment)?;
    let llm = LlmClient::new(&config, "fast", &environment)?;
    let mut interrupts = signal(SignalKind::interrupt())?;
    let server = Server::start(&config, devices, llm).await?;
    println!(
        "hearth-backend listening on ws://{}:{}",
        config.server.host,
        server.address().port()
    );
    interrupts.recv().await;
    server.stop().await;
    Ok(())
}
