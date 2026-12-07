//! ida-server: IDA fürs Zuhause. Nimmt Sprach-Boards (ESP32) per WebSocket entgegen – ein Raum pro Board,
//! alle gleichzeitig in einem Programm. Wake-Word und Echo-Filter machen die Boards selbst; hier laufen
//! das Gespräch mit IDA, Timer und die Website. Einstellungen über die Website (Port 8080).

mod board;
mod call;
mod card;
mod config;
mod dsp;
mod home;
mod mixer;
mod night;
mod photos;
mod room;
mod routines;
mod spotify;
mod timers;
mod tones;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_target(false)
        .init();

    let dir = PathBuf::from(std::env::var("IDA_SERVER_DATA").unwrap_or_else(|_| "/data".into()));
    std::fs::create_dir_all(&dir)?;
    let hub = room::Hub::load(dir);
    tracing::info!(
        "ida-server {} startet, {} Räume",
        env!("CARGO_PKG_VERSION"),
        hub.rooms().len()
    );
    tokio::spawn(timers::run(hub.clone()));
    tokio::spawn(night::run(hub.clone()));

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))).await?;
    tracing::info!(
        "Website http://<server>:{port}, Boards verbinden sich mit ws://<server>:{port}/board"
    );
    // Nur für den Spotify-Player im Docker-Netz (gibt das Spotify-Token heraus): diesen Port nie veröffentlichen
    let player_port: u16 = std::env::var("PLAYER_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8090);
    let player =
        tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], player_port))).await?;
    tokio::spawn(axum::serve(player, spotify::router(hub.clone())).into_future());

    axum::serve(listener, web::router(hub))
        .with_graceful_shutdown(async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod e2e;
