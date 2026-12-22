//! Standalone ServeMate and bundled apps have separate signed model lists.
//! A refresh lists new models. Only a client can request a download.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use base64::Engine;

use crate::config::Home;
use crate::models::{replace_catalogue, Catalogue};
use crate::server::Server;

const OWN_URL: &str = "https://gettalkmate.com/models/servemate.json";
const OWN_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgQUYyMEQ5QkYxRjAwNjQ0OQ0KUldSSlpBQWZ2OWtncjluajlpam1ZMlEwYUNkUHVYdzJ6bWFON3JZSWJVMGRTM2dnNFhVcjMrYjUNCg==";
const APP_URL: Option<&str> = option_env!("SERVEMATE_APP_CATALOGUE_URL");
const APP_PUBLIC_KEY: Option<&str> = option_env!("SERVEMATE_APP_CATALOGUE_KEY");
const SAVED: &str = "signed-catalogue.json";

/// Keep the original bytes and signature together across interrupted writes.
#[derive(serde::Serialize, serde::Deserialize)]
struct SignedList {
    json: String,
    signature: String,
}

/// Where a catalogue is published, and the key it must be signed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Feed {
    /// The catalogue's address. Its signature is at the same with `.sig`.
    url: &'static str,
    /// A minisign public key file, in base64.
    public_key: &'static str,
}

/// The feed this server follows: the app's when app-managed, else
/// ServeMate's own. `None` when that feed has no key or no address it
/// may fetch: the server then uses no catalogue from online.
fn feed() -> Option<Feed> {
    let (url, public_key) = if crate::models::app_managed() {
        match (APP_URL, APP_PUBLIC_KEY) {
            (None, None) => (
                option_env!("SERVERMATE_APP_CATALOGUE_URL"),
                option_env!("SERVERMATE_APP_CATALOGUE_KEY"),
            ),
            feed => feed,
        }
    } else {
        (Some(OWN_URL), Some(OWN_PUBLIC_KEY))
    };
    checked(url?, public_key?)
}

/// `url` and `public_key` as a feed, when the address is HTTPS and both are
/// there.
fn checked(url: &'static str, public_key: &'static str) -> Option<Feed> {
    let (url, public_key) = (url.trim(), public_key.trim());
    (url.starts_with("https://") && !public_key.is_empty()).then_some(Feed { url, public_key })
}

/// Puts the newest catalogue this server saved in use, when it is newer than
/// the one built in and signed with its feed's key. It writes nothing, so
/// any command can.
pub fn use_saved(home: &Home) {
    let Some(feed) = feed() else {
        return;
    };
    let saved = match home.read::<SignedList>(SAVED) {
        Ok(Some(saved)) => saved,
        // Older releases saved the two files separately.
        Ok(None) => {
            let (Ok(json), Ok(signature)) = (
                std::fs::read_to_string(home.file("catalogue.json")),
                std::fs::read_to_string(home.file("catalogue.json.sig")),
            ) else {
                return;
            };
            SignedList { json, signature }
        }
        Err(error) => {
            log::warn!("Cannot read the saved model list: {error:#}");
            return;
        }
    };
    match verified(saved.json.as_bytes(), &saved.signature, feed.public_key) {
        Ok(catalogue) => {
            let version = catalogue.version;
            if replace_catalogue(catalogue) {
                log::info!("Using model catalogue {version}");
            }
        }
        Err(error) => log::warn!("The saved model catalogue is not used: {error:#}"),
    }
}

/// Check at startup and then once a minute. An unchanged standalone
/// catalogue needs only a conditional GET. TalkMate keeps its own schedule.
pub fn follow(server: Arc<Server>) {
    let Some(feed) = feed() else { return };
    let interval = if crate::models::app_managed() {
        Duration::from_secs(6 * 3600)
    } else {
        Duration::from_secs(60)
    };
    tokio::spawn(async move {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        let mut tag = None;
        loop {
            match refresh(&http, feed, server.settings.home(), &mut tag).await {
                Ok(Some(version)) => {
                    log::info!("Using model catalogue {version}");
                    server.changes.tell();
                    server.ask_providers().await;
                }
                Ok(None) => {}
                Err(error) => log::debug!("Keeping the current model list: {error:#}"),
            }
            tokio::time::sleep(interval).await;
        }
    });
}

async fn refresh(
    http: &reqwest::Client,
    feed: Feed,
    home: &Home,
    tag: &mut Option<reqwest::header::HeaderValue>,
) -> anyhow::Result<Option<u32>> {
    use reqwest::header::{ETAG, IF_NONE_MATCH};
    let mut request = http.get(feed.url);
    if let Some(previous) = tag.as_ref() {
        request = request.header(IF_NONE_MATCH, previous);
    }
    let response = request.send().await?.error_for_status()?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    let next_tag = response.headers().get(ETAG).cloned();
    let json = response.bytes().await?;
    // Check the version again after verification. Avoid allocating permanent
    // model IDs or downloading a signature for a list we already have.
    #[derive(serde::Deserialize)]
    struct Version {
        version: u32,
    }
    if serde_json::from_slice::<Version>(&json)?.version <= crate::models::catalogue().version {
        *tag = next_tag;
        return Ok(None);
    }
    let signature = http
        .get(format!("{}.sig", feed.url))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let installed = install(home, &json, &signature, feed.public_key)?;
    // Retry mismatched pairs during publication, even with an unchanged ETag.
    *tag = next_tag;
    Ok(installed)
}

/// Puts `json` in use and saves it when its signature is the feed's and its
/// version is higher than the one in use. The version put in use, if any.
fn install(
    home: &Home,
    json: &[u8],
    signature: &str,
    public_key: &str,
) -> anyhow::Result<Option<u32>> {
    let catalogue = verified(json, signature, public_key)?;
    let version = catalogue.version;
    if version <= crate::models::catalogue().version {
        return Ok(None);
    }
    home.write(
        SAVED,
        &SignedList {
            json: std::str::from_utf8(json)?.to_owned(),
            signature: signature.to_owned(),
        },
    )?;
    Ok(replace_catalogue(catalogue).then_some(version))
}

/// The catalogue in `json`, when `signature` is `public_key`'s. Both keys
/// and signatures are minisign files in base64, as `minisign` and Tauri's
/// signer write them.
fn verified(json: &[u8], signature: &str, public_key: &str) -> anyhow::Result<Catalogue> {
    let base64 = |text: &str| -> anyhow::Result<String> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(text.trim())?;
        Ok(String::from_utf8(bytes)?)
    };
    let key = minisign_verify::PublicKey::decode(&base64(public_key)?)
        .context("the public key is not valid")?;
    let signature = minisign_verify::Signature::decode(&base64(signature)?)
        .context("the signature is not valid")?;
    key.verify(json, &signature, false)
        .context("the signature does not match")?;
    crate::models::read_online(std::str::from_utf8(json)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key pair as Tauri's signer makes one: the public key, in base64,
    /// and a function that signs as `tauri signer sign` does.
    fn signer() -> (String, impl Fn(&[u8]) -> String) {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let public = pair.pk.to_box().unwrap().to_string();
        let encode = |text: String| base64::engine::general_purpose::STANDARD.encode(text);
        let secret = pair.sk;
        let sign = move |data: &[u8]| {
            let signature =
                minisign::sign(None, &secret, std::io::Cursor::new(data), None, None).unwrap();
            encode(signature.to_string())
        };
        (encode(public), sign)
    }

    fn catalogue_at(version: u32) -> Vec<u8> {
        let mut raw: serde_json::Value =
            serde_json::from_str(include_str!("catalogue.json")).unwrap();
        raw["version"] = version.into();
        raw.to_string().into_bytes()
    }

    /// A catalogue is used only signed by the key, and only when it is newer
    /// than the one in use. One that was used is kept, signature and all.
    #[test]
    fn a_newer_signed_catalogue_is_used_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let (public, sign) = signer();
        let (_, other) = signer();
        let mut raw: serde_json::Value = serde_json::from_slice(&catalogue_at(1000)).unwrap();
        raw["model_manifest"] = serde_json::json!({"updated":"2027-01-01"});
        let mut added = raw["models"][0].clone();
        added["id"] = "next_speech".into();
        added["file"] = "next-speech.gguf".into();
        added["recommended"] = false.into();
        added["replaces"] = serde_json::json!([raw["models"][0]["id"]]);
        raw["models"].as_array_mut().unwrap().push(added);
        let newer = raw.to_string().into_bytes();

        let forged = install(&home, &newer, &other(&newer), &public);
        assert!(forged.is_err());
        let mut altered = newer.clone();
        altered.push(b' ');
        assert!(install(&home, &altered, &sign(&newer), &public).is_err());
        assert!(!home.file(SAVED).exists());

        let older = catalogue_at(0);
        assert_eq!(
            install(&home, &older, &sign(&older), &public).unwrap(),
            None
        );

        assert_eq!(
            install(&home, &newer, &sign(&newer), &public).unwrap(),
            Some(1000)
        );
        assert_eq!(crate::models::catalogue().version, 1000);
        let library = crate::models::Library::new(&home);
        let statuses = library.statuses();
        let added = statuses
            .iter()
            .find(|model| model.id == "next_speech")
            .unwrap();
        assert!(!added.installed && added.downloading.is_none());
        assert_eq!(
            crate::models::model_manifest().unwrap()["updated"],
            "2027-01-01"
        );
        let next = catalogue_at(1001);
        assert!(install(&home, &next, "", &public).is_err());
        assert!(install(&home, &next, &other(&next), &public).is_err());
        assert_eq!(
            install(&home, &older, &sign(&older), &public).unwrap(),
            None
        );
        let saved = home.read::<SignedList>(SAVED).unwrap().unwrap();
        assert_eq!(saved.json.as_bytes(), newer);
        assert_eq!(
            verified(saved.json.as_bytes(), &saved.signature, &public)
                .unwrap()
                .version,
            1000
        );
    }

    #[tokio::test]
    async fn offline_refresh_keeps_the_saved_list() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let (public, sign) = signer();
        let json = catalogue_at(1000);
        home.write(
            SAVED,
            &SignedList {
                json: String::from_utf8(json.clone()).unwrap(),
                signature: sign(&json),
            },
        )
        .unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", port.local_addr().unwrap());
        drop(port);
        let feed = Feed {
            url: url.leak(),
            public_key: public.leak(),
        };
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        assert!(refresh(&http, feed, &home, &mut None).await.is_err());
        let saved = home.read::<SignedList>(SAVED).unwrap().unwrap();
        assert!(verified(saved.json.as_bytes(), &saved.signature, feed.public_key).is_ok());
    }

    /// The keys built in are valid minisign keys, so a catalogue they
    /// signed can be checked.
    #[test]
    fn the_keys_built_in_are_minisign_keys() {
        for key in [Some(OWN_PUBLIC_KEY), APP_PUBLIC_KEY].into_iter().flatten() {
            let text = base64::engine::general_purpose::STANDARD
                .decode(key.trim())
                .unwrap();
            let text = std::str::from_utf8(&text).unwrap();
            assert!(minisign_verify::PublicKey::decode(text).is_ok());
        }
    }

    /// A feed needs an HTTPS address and a key: without either, no
    /// catalogue is fetched or used from online.
    #[test]
    fn a_feed_without_a_key_is_none() {
        assert_eq!(checked(OWN_URL, " "), None);
        assert_eq!(checked("http://example.com/catalogue.json", "key"), None);
        assert_eq!(
            checked(OWN_URL, "key"),
            Some(Feed {
                url: OWN_URL,
                public_key: "key"
            })
        );
        assert_eq!(feed(), checked(OWN_URL, OWN_PUBLIC_KEY));
    }

    #[test]
    fn a_saved_catalogue_signed_by_another_feed_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let (public, sign) = signer();
        let newer = catalogue_at(2000);
        home.write_private("catalogue.json", &newer).unwrap();
        home.write_private("catalogue.json.sig", sign(&newer).as_bytes())
            .unwrap();
        assert!(verified(&newer, &sign(&newer), &public).is_ok());
        use_saved(&home);
        assert_ne!(crate::models::catalogue().version, 2000);
    }
}
