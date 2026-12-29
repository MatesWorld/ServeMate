//! English vocabulary for the full Cohere Transcribe 2 Q8_0. Download only
//! Diarize's low-rank update and prepare the extra decoder once, locally.
//! The base file remains usable throughout and is never opened for writing.

use super::{Library, ModelFile};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tempfile::NamedTempFile;

mod decoder;

pub(super) const ID: &str = "cohere_transcribe_2";
pub(super) const EXTENSION: &str = "context-v2.3";
const BASE: &str = "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca";
const URL: &str = "https://huggingface.co/diarize-io/cohere-transcribe-2.0-context-lora/resolve/6fe5dcfca1769f6be9ade84d7d0577d6f46d083e/weights.pt";
// GGUF header and the 89 Q8_0 matrices from this exact base/adapter pair.
const DECODER_BYTES: u64 = 160_438_560;
const BYTES: usize = 28_376_770;
const SHA256: &str = "e1b22e6c2bd59a56515c4ed2a7914f0416cbcd418d463e7bb98824c4ac22116a";

impl Library {
    pub(super) fn context_ready(&self, model: &ModelFile) -> bool {
        model.sha256 == BASE
            && self
                .note(model, EXTENSION)
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() == DECODER_BYTES)
    }

    /// One worker for TalkMate's library. Wake on install/removal, including
    /// when the user never selects their already downloaded model.
    pub fn follow_cohere_context(self: &Arc<Self>) {
        let Some(model) = super::built_in()
            .speech_model(ID)
            .filter(|m| m.sha256 == BASE)
        else {
            return;
        };
        let library = Arc::clone(self);
        tokio::spawn(async move { library.watch_context(model, URL).await });
    }

    async fn watch_context(&self, model: &ModelFile, url: &str) {
        loop {
            if !self.path(model).is_file() || self.context_ready(model) {
                self.context_changed.notified().await;
                continue;
            }
            tokio::select! {
                _ = self.context_changed.notified() => continue,
                result = self.prepare_context(model, url) => match result {
                    Ok(()) => continue,
                    Err(error) => log::warn!("Cohere vocabulary will retry: {error:#}"),
                }
            }
            tokio::select! {
                _ = self.context_changed.notified() => (),
                _ = tokio::time::sleep(Duration::from_secs(3600)) => (),
            }
        }
    }

    async fn prepare_context(&self, model: &ModelFile, url: &str) -> Result<()> {
        let mut response = self.http.get(url).send().await?.error_for_status()?;
        let mut data = Vec::with_capacity(BYTES);
        while let Some(chunk) = response.chunk().await? {
            ensure!(chunk.len() <= BYTES - data.len(), "unexpected adapter size");
            data.extend_from_slice(&chunk);
        }
        ensure!(data.len() == BYTES, "incomplete adapter");
        let path = self.path(model);
        let file = tokio::task::spawn_blocking(move || -> Result<_> {
            ensure!(
                format!("{:x}", Sha256::digest(&data)) == SHA256,
                "unexpected adapter checksum"
            );
            let mut file = NamedTempFile::new_in(path.parent().context("model directory")?)?;
            decoder::build(&path, data, file.as_file_mut())?;
            ensure!(
                file.as_file().metadata()?.len() == DECODER_BYTES,
                "unexpected decoder size"
            );
            file.as_file().sync_all()?;
            Ok(file)
        })
        .await??;
        // A removal can interrupt the network request or the conversion.
        // Publish only a complete decoder and serialize with model removal.
        let _downloads = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        if self.path(model).is_file() {
            file.persist(self.note(model, EXTENSION))?;
            self.changes.tell();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;
    use crate::models::ModelKind;
    use std::fs;

    #[tokio::test]
    async fn new_download_requests_the_helper_and_survives_a_failed_response() {
        use std::sync::atomic::AtomicBool;
        use tokio::time::{timeout, Duration};

        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::new(&Home::at(dir.path())));
        let model = lib.model(ID, ModelKind::Speech).unwrap();
        assert_eq!(model.sha256, BASE);
        let nano = lib
            .model("cohere_transcribe_2_nano", ModelKind::Speech)
            .unwrap();
        fs::create_dir_all(&lib.directory).unwrap();
        fs::write(lib.path(&nano), "nano").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new()
            .route("/model", axum::routing::get(|| async { "base" }))
            .route(
                "/helper",
                axum::routing::get(move || async move {
                    tx.send(()).unwrap();
                    "truncated"
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let worker = lib.clone();
        let full = model.clone();
        let task = tokio::spawn(async move {
            worker
                .watch_context(&full, &format!("http://{address}/helper"))
                .await
        });
        // Only Nano is present. The worker must wait for the full download.
        tokio::task::yield_now().await;
        let mut download = (*model).clone();
        download.url = format!("http://{address}/model");
        download.bytes = 4;
        download.sha256 = format!("{:x}", Sha256::digest(b"base"));
        lib.fetch(&download, &AtomicBool::new(false)).await.unwrap();
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err());
        assert_eq!(fs::read(lib.installed(&model).unwrap()).unwrap(), b"base");
        assert!(!lib.model(ID, ModelKind::Speech).unwrap().vocabulary);
        assert!(!lib.note(&model, EXTENSION).exists());
        lib.remove(ID).unwrap();
        assert!(lib.installed(&nano).is_ok());
        task.abort();
    }

    #[test]
    fn completed_helper_survives_restart_and_is_removed_with_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let lib = Library::new(&home);
        let model = lib.model(ID, ModelKind::Speech).unwrap();
        fs::create_dir_all(&lib.directory).unwrap();
        fs::write(lib.path(&model), "base").unwrap();
        let helper = lib.note(&model, EXTENSION);
        fs::write(&helper, "truncated").unwrap();
        assert!(!lib.context_ready(&model));
        fs::File::create(&helper)
            .unwrap()
            .set_len(DECODER_BYTES)
            .unwrap();
        let reopened = Library::new(&home);
        reopened.remove_unlisted();
        assert!(reopened.model(ID, ModelKind::Speech).unwrap().vocabulary);
        assert!(
            !reopened
                .model("cohere_transcribe_2_nano", ModelKind::Speech)
                .unwrap()
                .vocabulary
        );
        reopened.remove(ID).unwrap();
        assert!(!helper.exists());
    }

    #[tokio::test]
    #[ignore = "requires SERVEMATE_TEST_COHERE_BASE and the public Diarize download"]
    async fn existing_install_gets_hints_without_restarting() {
        use crate::speech::{Speech, SpeechRequest};
        use base64::Engine;

        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::new(&Home::at(dir.path())));
        let model = lib.model(ID, ModelKind::Speech).unwrap();
        fs::create_dir_all(&lib.directory).unwrap();
        let path = lib.path(&model);
        fs::copy(crate::config::env("TEST_COHERE_BASE").unwrap(), &path).unwrap();
        #[cfg(not(target_os = "macos"))]
        fs::write(lib.device_choice(&model), "cpu").unwrap();
        let clip = include_bytes!("../../resources/device-test/medium.wav");
        let reader = hound::WavReader::new(std::io::Cursor::new(clip)).unwrap();
        let samples: Vec<_> = reader
            .into_samples::<i16>()
            .flat_map(|s| s.unwrap().to_le_bytes())
            .collect();
        let engine = Speech::new(lib.clone());
        let hear = |terms: &[&str]| {
            engine
                .transcribe(
                    &SpeechRequest {
                        model: ID.into(),
                        audio: base64::engine::general_purpose::STANDARD.encode(&samples),
                        token_times: true,
                        language: Some("en".into()),
                        vocabulary: terms.iter().map(|s| s.to_string()).collect(),
                    },
                    &transcribe_cpp::CancelToken::new(),
                )
                .unwrap()
        };
        let original = hear(&["Kwilter"]);
        assert!(original.text.contains("Quilter"), "{}", original.text);
        let mut changes = lib.changes.follow();
        lib.follow_cohere_context();
        tokio::time::timeout(Duration::from_secs(180), changes.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(lib.model(ID, ModelKind::Speech).unwrap().vocabulary);
        let hinted = hear(&["Kwilter"]);
        assert!(hinted.text.contains("Kwilter"), "{}", hinted.text);
        assert!(hinted.words.iter().any(|w| w.text.contains("Kwilter")));
        assert_eq!(hear(&[]).text, original.text);
        assert_eq!(fs::metadata(path).unwrap().len(), model.bytes);
        let context = lib.note(&model, EXTENSION);
        assert_eq!(fs::metadata(&context).unwrap().len(), DECODER_BYTES);
        lib.remove_unlisted();
        assert!(context.exists());
        engine.unload(ID);
        lib.remove(ID).unwrap();
        assert!(!context.exists());
    }
}
