//! opendesk-server: WebSocket signaling server. It introduces an agent and a
//! viewer so they can connect directly, and never sees their video or input.

use clap::Parser;
use opendesk_server::{run, Config};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(version, about = "Introduce OpenDesk agents and viewers to each other")]
struct Args {
    /// Address to listen on. Serves plain WebSocket: put a TLS reverse proxy in
    /// front of it for anything but local testing (see README).
    #[arg(long, default_value = "127.0.0.1:8080")]
    bind: String,

    /// Believe the X-Forwarded-For header for rate limiting. Only use this behind
    /// a reverse proxy that sets it, as clients can otherwise forge it.
    #[arg(long)]
    behind_proxy: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let listener = TcpListener::bind(&args.bind).await?;
    println!("signaling server listening on {}", listener.local_addr()?);
    run(
        listener,
        Config {
            behind_proxy: args.behind_proxy,
            ..Config::default()
        },
    )
    .await
}
