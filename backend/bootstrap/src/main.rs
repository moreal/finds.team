use std::io::IsTerminal;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::ExitCode;
use std::sync::Arc;

use bootstrap::settings::{Settings, SettingsError};
use bootstrap::{Application, StartError, SystemClock, delivery};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_ansi(std::io::stdout().is_terminal()).with_env_filter(filter).init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "Application failed to start");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), StartError> {
    if std::env::args().len() > 1 {
        return Err(SettingsError::new("Command line", "takes no arguments; use environment variables").into());
    }
    let settings = Settings::load(&std::env::vars().collect())?;
    let transport = delivery::transport(&settings.mail).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let port = settings.port;
    let application = Application::start(settings, transport, Arc::new(SystemClock)).await?;
    let listener = match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?,
    };
    tracing::info!(address = %listener.local_addr()?, "Listening");
    application
        .serve(listener, async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await?;
    Ok(())
}
