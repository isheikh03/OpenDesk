//! opendesk-agent: host side. Accept one viewer, then capture -> encode -> send,
//! while a second thread receives input events and injects them.

use std::net::{IpAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use opendesk_codec::CodecKind;
use opendesk_input::InputInjector;
use opendesk_session::host::{
    run_host_session, HostConfig, HostEvent, InputGuard, LogInjector, SAME_MACHINE_NOTE,
};
use opendesk_transport::{
    connect_agent, machine_fingerprint, Incoming, SignalingConfig, TcpTransport, Transport,
    DEFAULT_STUN_SERVER,
};

/// A send stuck this long on TCP means the viewer has stopped reading.
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_BIND: &str = "127.0.0.1:9000";
#[derive(Parser)]
#[command(
    version,
    about = "Share this machine's screen with one OpenDesk viewer"
)]
struct Args {
    /// Accept a direct TCP connection on this address, default 127.0.0.1:9000. Use
    /// 0.0.0.0:9000 to accept viewers from the LAN.
    #[arg(long, conflicts_with = "signaling")]
    bind: Option<String>,

    /// Connect through this signaling server (wss://host) instead, using WebRTC.
    #[arg(long, requires = "code")]
    signaling: Option<String>,

    /// Session code for the signaling server. Anyone who has it can connect, so
    /// make it long and random: for example, the output of `openssl rand -hex 8`.
    #[arg(long, requires = "signaling")]
    code: Option<String>,

    /// STUN server for finding a path across networks. Can be repeated.
    #[arg(long = "stun", default_value = DEFAULT_STUN_SERVER, conflicts_with = "no_stun")]
    stun: Vec<String>,

    /// Don't use a STUN server: only addresses this machine already has will work.
    #[arg(long)]
    no_stun: bool,

    /// Video codec. The viewer follows whichever is chosen.
    #[arg(long, default_value = "h264")]
    codec: CodecKind,

    /// Maximum frames per second.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=120))]
    fps: u32,

    /// H.264 target bitrate in kbit/s. By default it's chosen from the resolution
    /// and frame rate.
    #[arg(long, value_parser = clap::value_parser!(u32).range(100..=1_000_000))]
    bitrate_kbps: Option<u32>,

    /// Share the screen only: ignore all mouse and keyboard input from the viewer.
    #[arg(long)]
    view_only: bool,

    /// Print input events instead of injecting them. Needs no permissions.
    #[arg(long, conflicts_with = "view_only")]
    log_input: bool,
}

const CONTROL_WARNING: &str = "see this screen AND CONTROL THIS COMPUTER. Share it only with \
people you trust, or pass --view-only.";
const VIEW_WARNING: &str = "watch this screen. Share it only with people you trust.";

fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // Set up input before connecting, so a permissions problem shows up right
    // away instead of when a viewer connects.
    let mut injector: Option<Box<dyn InputInjector>> = if args.view_only {
        None
    } else if args.log_input {
        Some(Box::new(LogInjector))
    } else {
        Some(opendesk_input::create_injector()?)
    };
    let reach = if injector.is_some() {
        CONTROL_WARNING
    } else {
        VIEW_WARNING
    };

    let (transport, salt) = connect(&args, reach, &mut injector)?;
    // Tell the viewer on Ctrl+C, instead of leaving it to time out.
    let interrupted = transport.clone();
    ctrlc::set_handler(move || {
        interrupted.close();
        std::process::exit(0);
    })
    .context("cannot set up the Ctrl+C handler")?;
    let own_fingerprint = machine_fingerprint(&salt);
    // Logging can't feed back into a viewer on this machine, so it carries on.
    let keep_input_on_same_machine = args.log_input;

    let on_event: Arc<dyn Fn(HostEvent) + Send + Sync> = Arc::new(|event| match event {
        HostEvent::Status(line) => println!("{line}"),
        HostEvent::SameMachine => println!("{SAME_MACHINE_NOTE}"),
        HostEvent::Stats(stats) => println!("{stats}"),
        // This tool has no chat, and a viewer can't send it anything worth printing.
        HostEvent::Chat(_) | HostEvent::File(_) => {}
    });
    run_host_session(
        transport,
        HostConfig {
            codec: args.codec,
            fps: args.fps,
            bitrate_bps: args.bitrate_kbps.map(|kbps| kbps.saturating_mul(1000)),
            injector,
            guard: InputGuard {
                own_fingerprint,
                keep_input_on_same_machine,
            },
            share_clipboard: false,
        },
        Arc::default(),
        on_event,
    )
}

/// Wait for a viewer over whichever transport was chosen. Returns the connection
/// and the salt for machine fingerprints, which both ends share.
fn connect(
    args: &Args,
    reach: &str,
    injector: &mut Option<Box<dyn InputInjector>>,
) -> anyhow::Result<(Arc<dyn Transport>, String)> {
    if let (Some(url), Some(code)) = (&args.signaling, &args.code) {
        let config = SignalingConfig {
            url: url.clone(),
            code: code.clone(),
            ice_servers: ice_servers(args),
        };
        eprintln!("WARNING: no password yet: anyone with the session code can {reach}");
        if config.is_insecure_remote() {
            eprintln!(
                "WARNING: {url} isn't encrypted, so the session code can be read on the \
                 network. Use wss:// for anything but local testing."
            );
        }
        let transport = connect_agent(&config, &|status| println!("{status}"))?;
        println!("viewer connected (encrypted peer-to-peer)");
        return Ok((Arc::new(transport), code.clone()));
    }

    let bind = args.bind.as_deref().unwrap_or(DEFAULT_BIND);
    let listener = TcpListener::bind(bind).with_context(|| format!("cannot listen on {bind}"))?;
    let local = listener.local_addr()?;
    println!("listening on {local}, waiting for a viewer");
    if !local.ip().is_loopback() {
        eprintln!(
            "WARNING: no password or encryption on TCP: anyone who can reach this port can \
             {reach}"
        );
    }
    let (stream, peer) = listener.accept()?;
    drop(listener);
    println!("viewer connected from {peer}");
    let same_machine = is_same_machine(peer.ip(), stream.local_addr()?.ip());
    if same_machine && !args.log_input && injector.take().is_some() {
        println!("{SAME_MACHINE_NOTE}");
    }
    let transport = TcpTransport::new(stream, Incoming::ViewerMessages, TCP_WRITE_TIMEOUT)?;
    Ok((Arc::new(transport), String::new()))
}

fn ice_servers(args: &Args) -> Vec<String> {
    if args.no_stun {
        Vec::new()
    } else {
        args.stun.clone()
    }
}

fn is_same_machine(peer: IpAddr, local: IpAddr) -> bool {
    peer.is_loopback() || peer == local
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_and_own_address_count_as_the_same_machine() {
        let lan: IpAddr = "192.168.1.5".parse().unwrap();
        let other: IpAddr = "192.168.1.9".parse().unwrap();
        assert!(is_same_machine("127.0.0.1".parse().unwrap(), lan));
        assert!(is_same_machine("::1".parse().unwrap(), lan));
        assert!(is_same_machine(lan, lan));
        assert!(!is_same_machine(other, lan));
    }
}
