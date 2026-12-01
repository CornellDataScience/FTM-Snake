//! WebSocket listener for the view service. Each message gets one reply.
use std::{
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
    routing::any,
};
use tokio::net::TcpListener;

use super::view::View;

const HELP: &str = "Usage: view [--listen 0.0.0.0:8090]

Tells game servers whether they are primary or backup, and tells a browser
the primary's WebSocket URL. Pings are the only membership messages.";

const DEFAULT_LISTEN: &str = "0.0.0.0:8090";

type SharedView = Arc<Mutex<View>>;

pub async fn execute() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        Ok(Args::Help) => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Ok(Args::Listen(address)) => match listen(&address).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{error}\nRun with --help for usage.");
            ExitCode::from(2)
        }
    }
}

async fn listen(address: &str) -> Result<(), String> {
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("Cannot bind {address}: {error}"))?;
    let app = Router::new()
        .route("/", any(upgrade))
        .with_state(Arc::new(Mutex::new(View::new())));
    println!("view server listening on ws://{address}");
    axum::serve(listener, app)
        .await
        .map_err(|error| format!("View server stopped: {error}"))
}

async fn upgrade(upgrade: WebSocketUpgrade, State(view): State<SharedView>) -> Response {
    upgrade.on_upgrade(move |socket| session(socket, view))
}

async fn session(mut socket: WebSocket, view: SharedView) {
    while let Some(message) = socket.recv().await {
        let Ok(message) = message else { break };
        let Message::Text(text) = message else {
            if matches!(message, Message::Close(_)) {
                break;
            }
            continue;
        };
        let reply = {
            let mut view = view.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            view.handle_message(&text, Instant::now())
        };
        if socket.send(Message::text(reply)).await.is_err() {
            break;
        }
    }
}

enum Args {
    Help,
    Listen(String),
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let args: Vec<_> = args.into_iter().collect();
    match args.as_slice() {
        [] => Ok(Args::Listen(DEFAULT_LISTEN.to_string())),
        [flag] if flag == "--help" || flag == "-h" => Ok(Args::Help),
        [flag, address] if flag == "--listen" => {
            if address.parse::<std::net::SocketAddr>().is_err() {
                return Err(format!("Invalid listen address: {address}"));
            }
            Ok(Args::Listen(address.clone()))
        }
        [flag] if flag == "--listen" => Err("Missing value for --listen".into()),
        [flag, ..] => Err(format!("Unknown option: {flag}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_defaults_and_rejects_unknown_flags() {
        assert!(matches!(parse_args([]), Ok(Args::Listen(address)) if address == "0.0.0.0:8090"));
        assert!(matches!(
            parse_args(["--listen".into(), "127.0.0.1:8090".into()]),
            Ok(Args::Listen(address)) if address == "127.0.0.1:8090"
        ));
        assert!(matches!(parse_args(["--help".into()]), Ok(Args::Help)));
        assert!(parse_args(["--listen".into()]).is_err());
        assert!(parse_args(["--PB".into()]).is_err());
        assert!(parse_args(["--listen".into(), "not-an-address".into()]).is_err());
    }
}
