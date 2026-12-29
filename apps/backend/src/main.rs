//! Command line of the hearth server.

use std::error::Error;
use std::path::Path;
use std::process::{self, ExitCode, Stdio};

use clap::{Parser, Subcommand};
use hearth_backend::chatgpt::{Addresses, CALLBACK_ADDRESS, CHATGPT_PATH, ChatGpt};
use hearth_backend::config::{self, CONFIG_PATH};
use hearth_backend::devices::{DEVICES_PATH, DeviceStore};
use hearth_backend::llm::LlmClient;
use hearth_backend::server::Server;
use hearth_config::Environment;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use url::Url;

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
    /// Let hearth use your ChatGPT plan
    SignIn,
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
        Command::SignIn => sign_in().await?,
        Command::AddDevice { device_id } => println!("{}", devices.add(&device_id)?),
        Command::RemoveDevice { device_id } => devices.remove(&device_id)?,
    }
    Ok(())
}

async fn serve(devices: DeviceStore) -> Result<(), Box<dyn Error>> {
    let environment = Environment::read(Path::new(".env"))?;
    let config = config::load(Path::new(CONFIG_PATH), &environment)?;
    let chatgpt = ChatGpt::new(CHATGPT_PATH, Addresses::openai())?;
    let llm = LlmClient::new(&config, "fast", &environment, chatgpt.clone())?;
    let mut interrupts = signal(SignalKind::interrupt())?;
    let mut terminations = signal(SignalKind::terminate())?;
    let server = Server::start(&config, devices, llm).await?;
    println!(
        "hearth-backend listening on ws://{}:{}",
        config.server.host,
        server.address().port()
    );
    // Ctrl-C, or the end of the service.
    tokio::select! {
        _ = interrupts.recv() => {}
        _ = terminations.recv() => {}
    }
    server.stop().await;
    chatgpt.finish_renewals().await;
    Ok(())
}

async fn sign_in() -> Result<(), Box<dyn Error>> {
    let chatgpt = ChatGpt::new(CHATGPT_PATH, Addresses::openai())?;
    let listener = TcpListener::bind(CALLBACK_ADDRESS)
        .await
        .map_err(|error| format!("cannot listen on {CALLBACK_ADDRESS}: {error}"))?;
    let show = |link: &Url| {
        println!("Your questions and the recent conversation will go to OpenAI.");
        println!("Open this link to continue with ChatGPT:");
        println!("{link}");
        // Without a browser on this computer, the user opens the link on another one.
        let _ = process::Command::new("xdg-open")
            .arg(link.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    };
    chatgpt.sign_in(listener, show).await?;
    println!("You're using your ChatGPT plan.");
    println!("Manage usage: https://chatgpt.com/settings/usage");
    Ok(())
}
