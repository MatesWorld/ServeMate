//! ServeMate: runs speech and text models for apps on a computer the user
//! owns, with the user's own subscriptions. Apps on that computer and on
//! the owner's other devices reach it over HTTP (see `http.rs`).

mod apps;
mod catalogue_updates;
mod changes;
mod cloud;
mod codex;
mod config;
mod devices;
mod http;
mod lifetime;
mod live_api;
mod mcp;
mod models;
mod network;
mod problem;
mod recording;
mod server;
mod speech;
#[cfg(any(test, not(target_os = "macos")))]
mod speech_device;
#[cfg(target_os = "macos")]
mod speech_mac;
mod styling;
mod text;
mod tls;

use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use config::{Home, Settings};

/// How a server started with `--stop-with-parent` begins the one line it
/// writes to standard output once it listens: `port=47800`, the port in
/// decimal, then a line end. The program that started it reads the port
/// there, so it never has to guess which port the server got.
const PORT_LINE: &str = "port=";

// The commands, options and exit codes stay as ServerMate had them, so a
// program or script that ran `servermate` runs `servemate` the same way.
// (A doc comment here would become the help text.)
#[derive(Parser)]
#[command(name = "servemate", version, about)]
struct Cli {
    /// The folder of settings, sign-ins, devices and models; see "Where it
    /// keeps things" in docs/reference.md
    #[arg(long, global = true)]
    home: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (the default)
    Serve {
        /// Listen on this port instead of the saved one; 0 is any free port
        #[arg(long)]
        port: Option<u16>,
        /// Stop when the program that started the server ends. That program
        /// holds the server's standard input open for as long as it runs.
        /// Once the server listens, it writes one line to standard output,
        /// `port=` and the port, and nothing else.
        #[arg(long)]
        stop_with_parent: bool,
        /// Run as the server an app bundles, whose models change only with
        /// the app: a newer model list online only adds models, and no model
        /// retires by date
        #[arg(long)]
        app_managed: bool,
    },
    /// Stop the server that runs for this folder
    Stop,
    /// Show what the server can run and with which accounts
    Status,
    /// Show the Server Key that the owner's own programs connect with
    Key {
        /// Replace the key; added devices keep their own keys
        #[arg(long)]
        new: bool,
    },
    /// List the models that run on this computer and which are downloaded
    Models,
    /// Download a model
    Download { model: String },
    /// Remove a downloaded model
    Remove { model: String },
    /// Sign in to a provider in a browser
    SignIn { provider: SignInProvider },
    /// Sign out of a provider
    SignOut { provider: SignInProvider },
}

#[derive(Clone, Copy, ValueEnum)]
enum SignInProvider {
    Chatgpt,
    Antigravity,
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let home = Home::locate(cli.home)?;
    let command = cli.command.unwrap_or(Command::Serve {
        port: None,
        stop_with_parent: false,
        app_managed: false,
    });
    // A server takes its folder's lock before it reads its settings: a first
    // run creates them, and a second server must never write its own. A new
    // Server Key is written only under the lock too: a running server would
    // keep the old one, and nothing could stop it any more.
    // Keep it until the runtime has stopped its tasks and released the models.
    let _lock = match command {
        Command::Serve { .. } | Command::Key { new: true } => {
            let Some(lock) = lifetime::lock(&home)? else {
                if let Command::Key { .. } = command {
                    anyhow::bail!(
                        "A ServeMate runs for this folder. Stop it first (`servemate stop`), then make a new key."
                    );
                }
                eprintln!("A ServeMate already runs for this folder.");
                std::process::exit(lifetime::ALREADY_RUNNING);
            };
            Some(lock)
        }
        _ => None,
    };
    run(home, command)
}

#[tokio::main]
async fn run(home: Home, command: Command) -> Result<()> {
    if let Command::Stop = command {
        return lifetime::stop_running(&home).await;
    }
    if let Command::Serve {
        app_managed: true, ..
    } = command
    {
        models::set_app_managed();
    }
    catalogue_updates::use_saved(&home);
    let settings = Arc::new(Settings::open(home)?);
    match command {
        Command::Serve {
            port,
            stop_with_parent,
            app_managed: _,
        } => serve(settings, port, stop_with_parent).await,
        Command::Stop => unreachable!("handled above"),
        Command::Status => status(settings).await,
        Command::Key { new } => {
            if new {
                settings.update(|config| config.key = config::new_key())?;
            }
            println!("{}", settings.get().key);
            Ok(())
        }
        Command::Models => {
            for model in server::Server::new(settings).library.statuses() {
                let state = if model.installed {
                    "downloaded"
                } else {
                    "not downloaded"
                };
                println!(
                    "{:<18} {} ({} MB, {state})",
                    model.id,
                    model.name,
                    model.bytes / 1_000_000
                );
            }
            Ok(())
        }
        Command::Download { model } => download(settings, &model).await,
        Command::Remove { model } => {
            server::Server::new(settings).remove_model(&model).await?;
            println!("Removed.");
            Ok(())
        }
        Command::SignIn {
            provider: SignInProvider::Chatgpt,
        } => sign_in_chatgpt(settings).await,
        Command::SignOut {
            provider: SignInProvider::Chatgpt,
        } => {
            let server = server::Server::new(settings);
            server.text.chatgpt.sign_out().await?;
            println!("ChatGPT is signed out.");
            Ok(())
        }
        Command::SignIn {
            provider: SignInProvider::Antigravity,
        } => sign_in_antigravity(settings).await,
        Command::SignOut {
            provider: SignInProvider::Antigravity,
        } => {
            let server = server::Server::new(settings);
            server.text.antigravity.sign_out().await?;
            println!("Antigravity is signed out.");
            Ok(())
        }
    }
}

/// Runs the server. `for_parent` is a server started as a program's helper:
/// it stops when that program ends (see `lifetime.rs`), and the program
/// learns where it listens from [`PORT_LINE`].
async fn serve(settings: Arc<Settings>, port: Option<u16>, for_parent: bool) -> Result<()> {
    let config = settings.get();
    let home = settings.home().clone();
    let server = server::Server::new(settings);
    server.library.discard_interrupted_imports();
    server.move_off_retired_models();
    if models::app_managed() {
        server.library.remove_unlisted();
        server.library.follow_cohere_context();
    } else {
        server.library.remove_old_partials();
    }
    catalogue_updates::follow(Arc::clone(&server));
    let door = network::open(Arc::clone(&server), port.unwrap_or(config.port)).await?;
    // Port 0 asks for any free port: the door knows the one it got.
    let port = door.port();
    server.set_port(port);
    lifetime::note_running(&home, port);
    if for_parent {
        lifetime::stop_with_parent(Arc::clone(&server.shutdown));
        // Nothing else goes to standard output, and never the Server Key:
        // whatever started the server may keep what it reads.
        use std::io::Write;
        let mut output = std::io::stdout().lock();
        let _ = writeln!(output, "{PORT_LINE}{port}").and_then(|()| output.flush());
    } else {
        println!("ServeMate is running.");
        println!("  Settings:   open http://127.0.0.1:{port} in a browser on this computer");
        println!("  Server Key: {}", config.key);
        println!(
            "  {}",
            if server.on_network() {
                "Other devices that were added can connect."
            } else {
                "Only this computer can connect. Add a device on the settings page to let it in."
            }
        );
    }
    let served = network::serve(server, door).await;
    lifetime::remove_note(&home);
    served
}

async fn status(settings: Arc<Settings>) -> Result<()> {
    // What another device pins: the server's key, by this fingerprint. It
    // is read, never made: the server makes its key when it first runs.
    match tls::Tls::fingerprint_in(settings.home())? {
        Some(fingerprint) => println!("Fingerprint: {}", tls::hex(&fingerprint)),
        None => println!("Fingerprint: none yet; the server makes its key when it first runs"),
    }
    let server = server::Server::new(settings);
    for provider in server.text.statuses().await {
        let state = match (provider.ready, provider.problem) {
            (true, _) => "ready".to_string(),
            (false, Some(problem)) => format!("{problem:?}"),
            (false, None) => "not ready".to_string(),
        };
        let account = provider
            .account
            .map(|account| format!(" ({account})"))
            .unwrap_or_default();
        let model = provider
            .default_model
            .map(|model| format!(", model {model}"))
            .unwrap_or_default();
        println!("{}: {state}{account}{model}", provider.name);
    }
    Ok(())
}

/// Downloads a model, printing how far it is until it is done.
async fn download(settings: Arc<Settings>, id: &str) -> Result<()> {
    let server = server::Server::new(settings);
    server.library.start_download(id)?;
    loop {
        let statuses = server.library.statuses();
        let model = statuses
            .iter()
            .find(|model| model.id == id)
            .context("the model is gone")?;
        match model.downloading {
            Some(progress) => eprint!("\rDownloading {}: {:.0}%", model.name, progress * 100.0),
            None if model.installed => {
                eprintln!("\r{} is downloaded.        ", model.name);
                return Ok(());
            }
            None => bail!("{} could not be downloaded", model.name),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// Signs in to Antigravity from this terminal: the page opens in any
/// browser, and the code Google shows there is typed here.
async fn sign_in_antigravity(settings: Arc<Settings>) -> Result<()> {
    let server = server::Server::new(settings);
    let (url, _) = server.text.antigravity.begin_sign_in().await?;
    println!("Open this page in a browser and sign in with Google:\n{url}");
    println!("Then paste the code Google shows, and press Enter:");
    let code = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|_| line)
    })
    .await??;
    server.text.antigravity.finish_sign_in(&code).await?;
    println!("Antigravity is signed in.");
    Ok(())
}

async fn sign_in_chatgpt(settings: Arc<Settings>) -> Result<()> {
    let server = server::Server::new(settings);
    let started = server.text.chatgpt.begin_sign_in().await?;
    println!(
        "Sign in to ChatGPT in the browser. If no page opened, go to:\n{}",
        started.url
    );
    if let Err(error) = open::that(&started.url) {
        log::debug!("the browser could not be opened: {error}");
    }
    match started.finished.await {
        Ok(Ok(account)) => {
            println!(
                "ChatGPT is signed in{}.",
                account
                    .map(|account| format!(" as {account}"))
                    .unwrap_or_default()
            );
            Ok(())
        }
        Ok(Err(error)) => bail!("sign-in failed: {error}"),
        Err(_) => bail!("sign-in was not completed in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What programs and scripts written for ServerMate run, whatever the
    /// binary is called: TalkMate ships it as `talkmate-server`.
    #[test]
    fn the_commands_of_servermate_still_parse() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let runs = [
            &["servermate"][..],
            &["talkmate-server", "serve", "--app-managed"],
            &["servermate", "serve", "--stop-with-parent", "--port", "0"],
            &["servermate", "--home", "/tmp/a", "stop"],
            &["servermate", "status"],
            &["servermate", "key", "--new"],
            &["servermate", "models"],
            &["servermate", "download", "fluid_speech_pro"],
            &["servermate", "remove", "fluid_speech_pro"],
            &["servermate", "sign-in", "chatgpt"],
            &["servermate", "sign-out", "antigravity"],
        ];
        for run in runs {
            assert!(Cli::try_parse_from(run).is_ok(), "{run:?}");
        }
        let Some(Command::Serve {
            port: Some(0),
            stop_with_parent: true,
            app_managed: true,
        }) = Cli::try_parse_from([
            "servemate",
            "serve",
            "--stop-with-parent",
            "--port",
            "0",
            "--app-managed",
        ])
        .unwrap()
        .command
        else {
            panic!("serve's options changed");
        };
        assert_eq!(PORT_LINE, "port=");
        assert_eq!(lifetime::ALREADY_RUNNING, 3);
    }
}
