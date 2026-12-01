mod ask;
mod assistant;
mod cache;
mod catalog;
mod connections;
mod details;
mod hanviet;
mod home;
mod importer;
mod lg_devmode;
mod mcp;
mod media_command;
mod mediainfo;
mod personal;
mod romanize;
mod series;
mod settings;
mod subtitles_fetch;
mod tv;
mod webui;

use std::{net::SocketAddr, path::PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "BuiMediaCave NAS prototype")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(long, default_value = "127.0.0.1:8090")]
        listen: SocketAddr,
        #[arg(
            long,
            env = "MEDIACAVE_BASE_URL",
            default_value = "http://127.0.0.1:8090"
        )]
        base_url: String,
        #[arg(long, default_value = "/media")]
        media_dir: PathBuf,
        #[arg(long, default_value = "/config/pilot.json")]
        catalog: PathBuf,
        #[arg(long, default_value = "pilot.sqlite")]
        db: PathBuf,
        #[arg(long, default_value = "household")]
        profile: String,
    },
    Mcp {
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value = "household")]
        profile: String,
    },
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Serve {
            listen,
            base_url,
            media_dir,
            catalog,
            db,
            profile,
        } => tv::serve(listen, &base_url, &media_dir, &catalog, &db, profile).await,
        Command::Mcp { db, profile } => mcp::run(&db, &profile),
    }
}
