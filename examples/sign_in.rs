//! Signs in with Google in the browser, then lists the servers, the libraries of the
//! first server and the first 10 medias of its first library.
//!
//! ```text
//! REDSEAT_GOOGLE_CLIENT_FILE=path/to/client_secret_....json \
//!     cargo run --example sign_in --features open-browser
//! ```
//!
//! The file is the JSON Google Cloud gives for a "Desktop app" OAuth client.
//! `REDSEAT_GOOGLE_DESKTOP_CLIENT_ID` and `REDSEAT_GOOGLE_DESKTOP_CLIENT_SECRET`
//! work too.
//!
//! Optional: `REDSEAT_CLOUD_URL` (default `https://www.redseat.cloud`).

use std::process::ExitCode;

use redseat_api::google::{GoogleDesktopConfig, GoogleSignIn};
use redseat_api::types::media::MediaQuery;
use redseat_api::{CloudClient, RedseatClient, ServerApi};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match google_config() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    match run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error ({:?}): {error}", error.kind());
            ExitCode::FAILURE
        }
    }
}

/// The Google "Desktop app" client, from its JSON file or from two variables.
fn google_config() -> Result<GoogleDesktopConfig, String> {
    if let Some(path) = env("REDSEAT_GOOGLE_CLIENT_FILE") {
        let json = std::fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
        return GoogleDesktopConfig::from_json(&json).map_err(|error| format!("{path}: {error}"));
    }
    match (
        env("REDSEAT_GOOGLE_DESKTOP_CLIENT_ID"),
        env("REDSEAT_GOOGLE_DESKTOP_CLIENT_SECRET"),
    ) {
        (Some(client_id), Some(client_secret)) => {
            Ok(GoogleDesktopConfig::new(client_id, client_secret))
        }
        _ => Err(
            "Set REDSEAT_GOOGLE_CLIENT_FILE to the JSON file of a Google OAuth client of \
                  type \"Desktop app\" (or REDSEAT_GOOGLE_DESKTOP_CLIENT_ID and \
                  REDSEAT_GOOGLE_DESKTOP_CLIENT_SECRET)."
                .to_owned(),
        ),
    }
}

async fn run(config: GoogleDesktopConfig) -> redseat_api::Result<()> {
    let sign_in = GoogleSignIn::start(config).await?;
    let url = sign_in.authorization_url().to_owned();
    #[cfg(feature = "open-browser")]
    if redseat_api::google::open_browser(&url).is_err() {
        println!("Open this URL to sign in:\n{url}");
    }
    #[cfg(not(feature = "open-browser"))]
    println!("Open this URL to sign in:\n{url}");
    println!("Waiting for the browser...");
    let google = sign_in.finish().await?;

    let cloud = match env("REDSEAT_CLOUD_URL") {
        Some(url) => CloudClient::http_with_url(&url)?,
        None => CloudClient::http()?,
    };
    let session = cloud.sign_in_with_google_id_token(&google.id_token).await?;
    println!(
        "Signed in as {} ({})",
        session.user.name.as_deref().unwrap_or("?"),
        session.user.email.as_deref().unwrap_or("no email")
    );

    let servers = cloud.list_servers(&session.token).await?;
    println!("\n{} server(s):", servers.len());
    for server in &servers {
        println!(
            "  {} {}{}",
            server.id,
            server.name.as_deref().unwrap_or("(no name)"),
            if server.member == Some(false) {
                " [saved only]"
            } else {
                ""
            }
        );
    }
    let Some(server) = servers.first() else {
        return Ok(());
    };

    let client =
        RedseatClient::connect_http(server, cloud.clone(), &session.token, Default::default())
            .await?;
    let api = ServerApi::new(client);
    let libraries = api.get_libraries().await?;
    println!(
        "\n{} library(ies) on {}:",
        libraries.len(),
        server.name.as_deref().unwrap_or(&server.id)
    );
    for library in &libraries {
        println!(
            "  {} {} ({:?}{})",
            library.id,
            library.name,
            library.kind,
            if library.crypt == Some(true) {
                ", encrypted"
            } else {
                ""
            }
        );
    }
    let Some(library) = libraries.first() else {
        return Ok(());
    };

    let library = api.library(library.clone());
    let query = MediaQuery {
        limit: Some(10),
        ..Default::default()
    };
    let page = library.get_medias_page(&query).await?;
    println!(
        "\nFirst {} media(s) of {}:",
        page.medias.len(),
        library.library().name
    );
    for media in &page.medias {
        let media = &media.item;
        println!("  {} {} ({})", media.id, media.name, media.mimetype);
    }
    if let Some(key) = page.next_page_key {
        println!("  next page key: {key}");
    }
    Ok(())
}
