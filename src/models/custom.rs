//! Imports belong to this installation, outside the signed catalogue. A
//! directory rename commits the weights and their receipt together.
use super::*;
use crate::text::local::LocalText;
use anyhow::{ensure, Context, Result};
use std::fs;
use std::io::{Read, Write};
use std::time::Duration;

pub fn is_custom(id: &str) -> bool {
    id.starts_with("custom-")
}

pub enum Import {
    Location(ImportLocation),
    Upload(axum::extract::Multipart),
}

#[derive(Deserialize)]
pub struct ImportLocation {
    pub path: Option<PathBuf>,
    pub repository: Option<String>,
    pub file: Option<String>,
    pub token: Option<String>,
    #[serde(default)]
    pub instructions: String,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Imported {
    Choose {
        files: Vec<String>,
    },
    Added {
        id: String,
        name: String,
        kind: ModelKind,
    },
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    name: String,
    bytes: u64,
    digest: String,
    family: String,
    languages: Vec<String>,
    vocabulary: bool,
    token_times: bool,
    template: Option<[String; 2]>,
}

impl Receipt {
    fn card(self) -> Result<ModelFile> {
        ensure!(
            self.digest.len() == 64 && self.digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid digest"
        );
        let text = self.family == TEXT_FAMILY;
        ensure!(
            if text {
                self.template.is_some()
            } else {
                !self.family.is_empty() && self.template.is_none()
            },
            "Unsupported model"
        );
        let id = format!("custom-{}", self.digest);
        Ok(ModelFile {
            file: format!("{id}.gguf"),
            id: id.leak(),
            name: self.name,
            kind: if text {
                ModelKind::Text
            } else {
                ModelKind::Speech
            },
            language: !text && self.family != "parakeet" && !self.languages.is_empty(),
            family: self.family,
            badge: "Imported".into(),
            recommended: false,
            more: false,
            added: None,
            retires: None,
            successor: None,
            replaces: vec![],
            meters: vec![],
            bytes: self.bytes,
            vocabulary: self.vocabulary,
            token_times: self.token_times,
            languages: self.languages,
            writing_style: false,
            template: self.template,
            url: String::new(),
            sha256: self.digest,
            coreml: None,
            storage: Storage::File,
        })
    }
}

pub(super) struct Registry {
    root: PathBuf,
    entries: RwLock<Vec<Arc<ModelFile>>>,
    importing: tokio::sync::Mutex<()>,
}
impl Registry {
    pub(super) fn open(home: &Home) -> Self {
        let root = home.file("custom-models");
        let mut entries = Vec::new();
        for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir())
                || !entry.file_name().to_string_lossy().starts_with("custom-")
            {
                continue;
            }
            let Ok(data) = fs::read(entry.path().join("model.json")) else {
                continue;
            };
            let Ok(receipt) = serde_json::from_slice::<Receipt>(&data) else {
                continue;
            };
            if entry.file_name() != std::ffi::OsStr::new(&format!("custom-{}", receipt.digest)) {
                continue;
            }
            if !fs::symlink_metadata(entry.path().join("model.gguf"))
                .is_ok_and(|m| m.is_file() && m.len() == receipt.bytes)
            {
                continue;
            }
            if let Ok(card) = receipt.card() {
                entries.push(Arc::new(card));
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            root,
            entries: RwLock::new(entries),
            importing: Default::default(),
        }
    }
    pub(super) fn path(&self, id: &str) -> PathBuf {
        self.root.join(id).join("model.gguf")
    }
    pub(super) fn models(&self) -> Vec<Arc<ModelFile>> {
        self.entries.read().unwrap().clone()
    }
    pub(super) fn remove(&self, id: &str) -> Result<(), ServerError> {
        let mut entries = self.entries.write().unwrap();
        let index = entries
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| unknown(id))?;
        fs::remove_dir_all(self.root.join(id)).map_err(ServerError::upstream)?;
        entries.remove(index);
        Ok(())
    }
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
struct Repo {
    sha: String,
    siblings: Vec<Sibling>,
}
#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    size: Option<u64>,
    lfs: Option<Lfs>,
}
#[derive(Deserialize)]
struct Lfs {
    sha256: String,
}

fn repository(input: &str) -> Result<&str> {
    let input = input.trim().trim_end_matches('/');
    let id = input
        .strip_prefix("https://huggingface.co/")
        .unwrap_or(input);
    ensure!(
        id.split('/').count() == 2
            && id.split('/').all(|part| !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))),
        "Enter a Hugging Face repository link or owner/name."
    );
    Ok(id)
}

fn single_file(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    name.ends_with(".gguf")
        && !name.contains("mmproj")
        && !name.contains("-of-0")
        && path
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.contains('\\'))
}

async fn remote(
    repo: &str,
    token: Option<&str>,
    file: Option<&str>,
    target: &Path,
) -> Result<Result<(String, String), Vec<String>>> {
    let id = repository(repo)?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()?;
    // reqwest strips Authorization on cross-host redirects to the storage CDN.
    let get = |url: url::Url| {
        let request = client.get(url);
        match token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    };
    let response = get(format!("https://huggingface.co/api/models/{id}?blobs=true").parse()?)
        .send()
        .await
        .context("Could not reach Hugging Face.")?;
    ensure!(
        response.status().is_success(),
        "Check the repository and your Hugging Face read token."
    );
    let repo: Repo = response
        .json()
        .await
        .context("Could not read the repository.")?;
    ensure!(
        repo.sha.len() == 40 && repo.sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Missing repository revision."
    );
    let mut files = repo
        .siblings
        .into_iter()
        .filter(|f| single_file(&f.rfilename))
        .collect::<Vec<_>>();
    ensure!(!files.is_empty(), "No single-file GGUF model found.");
    if files.len() > 1 && file.is_none() {
        return Ok(Err(files.into_iter().map(|f| f.rfilename).collect()));
    }
    let chosen = if let Some(name) = file {
        files
            .into_iter()
            .find(|f| f.rfilename == name)
            .context("Choose a file in this repository.")?
    } else {
        files.remove(0)
    };
    let expected = chosen
        .lfs
        .context("Missing Hugging Face file checksum.")?
        .sha256;
    let mut url: url::Url = format!("https://huggingface.co/{id}/resolve/{}", repo.sha).parse()?;
    url.path_segments_mut()
        .unwrap()
        .extend(chosen.rfilename.split('/'));
    let mut response = get(url)
        .send()
        .await
        .context("Could not download the model.")?;
    ensure!(
        response.status() == 200,
        "Hugging Face refused the download. Check access to the model."
    );
    let size = chosen.size.context("Missing Hugging Face file size.")?;
    let mut out = tokio::fs::File::create(target).await?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    while let Some(chunk) = response.chunk().await.context("Download interrupted.")? {
        use tokio::io::AsyncWriteExt;
        bytes += chunk.len() as u64;
        ensure!(bytes <= size, "Download exceeds the expected size.");
        hash.update(&chunk);
        out.write_all(&chunk).await?;
    }
    out.sync_all().await?;
    let digest = format!("{:x}", hash.finalize());
    ensure!(
        bytes == size && digest == expected,
        "The download failed its checksum."
    );
    Ok(Ok((chosen.rfilename, digest)))
}

fn copy_local(source: &Path, target: &Path) -> Result<String> {
    ensure!(
        source.is_absolute()
            && source.is_file()
            && source
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(single_file),
        "Choose one local GGUF file."
    );
    let mut file = fs::File::open(source)?;
    let mut out = fs::File::create(target)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        out.write_all(&buffer[..n])?;
    }
    out.sync_all()?;
    Ok(format!("{:x}", hash.finalize()))
}

// A browser file picker supplies the bytes, never a usable filesystem path.
// Keep the file on this computer and stream it into the same staging area
// used for Hub downloads. Only the small instructions field is buffered.
async fn upload(
    mut form: axum::extract::Multipart,
    path: &Path,
) -> Result<(String, String, String)> {
    use tokio::io::AsyncWriteExt;
    let mut instructions = Vec::new();
    let mut file = None;
    while let Some(mut field) = form.next_field().await? {
        match field.name() {
            Some("instructions") => {
                while let Some(chunk) = field.chunk().await? {
                    ensure!(
                        instructions.len() + chunk.len() <= 8192,
                        "Shorten the cleanup instructions."
                    );
                    instructions.extend_from_slice(&chunk);
                }
            }
            Some("model") if file.is_none() => {
                let name = field
                    .file_name()
                    .filter(|name| !name.contains('/') && single_file(name))
                    .context("Choose one local GGUF file.")?
                    .to_owned();
                let mut out = tokio::io::BufWriter::with_capacity(
                    1024 * 1024,
                    tokio::fs::File::create(path).await?,
                );
                let mut hash = Sha256::new();
                while let Some(chunk) = field.chunk().await? {
                    hash.update(&chunk);
                    out.write_all(&chunk).await?;
                }
                out.flush().await?;
                out.get_ref().sync_all().await?;
                file = Some((name, format!("{:x}", hash.finalize())));
            }
            _ => anyhow::bail!("Choose one local GGUF file."),
        }
    }
    let (name, digest) = file.context("Choose one local GGUF file.")?;
    Ok((name, digest, String::from_utf8(instructions)?))
}

impl Library {
    /// Only at server startup, under the home lock. A CLI reader can open
    /// the registry during an active upload and must leave staging alone.
    pub fn discard_interrupted_imports(&self) {
        for entry in fs::read_dir(&self.custom.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                if let Err(error) = fs::remove_dir_all(entry.path()) {
                    log::warn!("Could not remove an interrupted model import: {error}");
                }
            }
        }
    }

    pub async fn import(&self, source: Import, text: &LocalText) -> Result<Imported> {
        let _guard = self
            .custom
            .importing
            .try_lock()
            .context("Another import is in progress.")?;
        let stage = Stage(self.custom.root.join(uuid::Uuid::new_v4().to_string()));
        fs::create_dir_all(&stage.0)?;
        let path = stage.0.join("model.gguf");
        let (name, digest, instructions) = match source {
            Import::Upload(form) => upload(form, &path).await?,
            Import::Location(input) => {
                let (name, digest) = match (input.path, input.repository) {
                    (Some(source), None) => {
                        let target = path.clone();
                        let name = source
                            .file_name()
                            .context("Choose a file.")?
                            .to_string_lossy()
                            .into_owned();
                        let digest =
                            tokio::task::spawn_blocking(move || copy_local(&source, &target))
                                .await??;
                        (name, digest)
                    }
                    (None, Some(repo)) => {
                        match remote(&repo, input.token.as_deref(), input.file.as_deref(), &path)
                            .await?
                        {
                            Ok(found) => found,
                            Err(files) => return Ok(Imported::Choose { files }),
                        }
                    }
                    _ => anyhow::bail!("Choose a file or a repository."),
                };
                (name, digest, input.instructions)
            }
        };
        ensure!(
            instructions.len() <= 8192 && !instructions.contains('\0'),
            "Shorten the cleanup instructions."
        );
        let name = Path::new(&name)
            .file_stem()
            .context("Missing model name.")?
            .to_string_lossy()
            .chars()
            .take(120)
            .collect::<String>();
        let id = format!("custom-{digest}");
        let mut header = [0u8; 24];
        fs::File::open(&path)?
            .read_exact(&mut header)
            .context("Incomplete GGUF file.")?;
        ensure!(
            &header[..4] == b"GGUF"
                && matches!(u32::from_le_bytes(header[4..8].try_into()?), 2 | 3)
                && (1..=1_000_000).contains(&u64::from_le_bytes(header[8..16].try_into()?))
                && (1..=1_000_000).contains(&u64::from_le_bytes(header[16..].try_into()?)),
            "Invalid GGUF header."
        );
        let mut receipt = Receipt {
            name: name.clone(),
            bytes: fs::metadata(&path)?.len(),
            digest,
            family: TEXT_FAMILY.into(),
            languages: vec![],
            vocabulary: false,
            token_times: false,
            template: None,
        };
        let probe = path.clone();
        let speech = tokio::task::spawn_blocking(move || {
            transcribe_cpp::Model::load_with(
                probe,
                &transcribe_cpp::ModelOptions {
                    metadata_only: true,
                    ..Default::default()
                },
            )
            .ok()
            .and_then(|m| {
                Some((
                    m.arch(),
                    m.roles().contains(transcribe_cpp::Role::Asr),
                    m.capabilities().ok()?,
                    m.supports(transcribe_cpp::Feature::Vocabulary),
                ))
            })
        })
        .await?;
        if let Some((family, asr, caps, vocabulary)) = speech {
            // TalkMate feeds mono 16 kHz windows, up to 12 s plus 3 s lookahead.
            ensure!(
                asr && caps.native_sample_rate == 16000
                    && (caps.max_audio_ms == 0 || caps.max_audio_ms >= 15_000),
                "Choose a 16 kHz transcription model that accepts 15 seconds of audio."
            );
            ensure!(
                family != "parakeet"
                    || caps.max_timestamp_kind == transcribe_cpp::TimestampKind::Token,
                "Parakeet needs token timestamps."
            );
            receipt.family = family;
            receipt.languages = caps.languages;
            receipt.vocabulary = vocabulary;
            receipt.token_times = matches!(
                caps.max_timestamp_kind,
                transcribe_cpp::TimestampKind::Token | transcribe_cpp::TimestampKind::Word
            );
        } else {
            receipt.template = Some(text.inspect(path, instructions.trim().into()).await?);
        }
        let encoded = serde_json::to_vec(&receipt)?;
        let mut entries = self.custom.entries.write().unwrap();
        let dest = self.custom.root.join(&id);
        if let Some(existing) = entries.iter_mut().find(|m| m.id == id) {
            ensure!(
                existing.template != receipt.template,
                "This model is already installed."
            );
            Home::at(&dest).write_private("model.json", &encoded)?;
            *existing = Arc::new(receipt.card()?);
        } else {
            let card = receipt.card()?;
            Home::at(&stage.0).write_private("model.json", &encoded)?;
            fs::rename(&stage.0, &dest)?;
            entries.push(Arc::new(card));
        }
        let kind = entries.iter().find(|m| m.id == id).unwrap().kind;
        drop(entries);
        self.changes.tell();
        Ok(Imported::Added { id, name, kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::local::CompletionRequest;
    #[tokio::test]
    #[ignore = "downloads a GGUF fixture from the Hub"]
    async fn hub_file_selection_and_checksum() {
        let folder = tempfile::tempdir().unwrap();
        let dest = folder.path().join("model.gguf");
        let repo = "ggml-org/models";
        let files = remote(repo, None, None, &dest).await.unwrap().unwrap_err();
        let name = "tinyllamas/stories260K.gguf";
        assert!(files.iter().any(|path| path == name));
        assert!(!dest.exists());
        let (_, digest) = remote(repo, None, Some(name), &dest)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            digest,
            format!("{:x}", Sha256::digest(fs::read(dest).unwrap()))
        );
    }

    #[test]
    fn repository_and_files_are_confined_to_the_hub() {
        assert_eq!(
            repository("https://huggingface.co/owner/name/").unwrap(),
            "owner/name"
        );
        for invalid in [
            "../name",
            "a/b/../x",
            "https://other.org/a/b",
            "a/b?token=abc",
            "user@host/model",
        ] {
            assert!(repository(invalid).is_err());
        }
        assert!(single_file("q4/model.gguf"));
        for invalid in [
            "../model.gguf",
            "weights.bin",
            "mmproj-f16.gguf",
            "part-00001-of-00002.gguf",
        ] {
            assert!(!single_file(invalid));
        }
    }

    #[test]
    fn startup_removes_only_interrupted_import_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Home::at(tmp.path());
        let root = home.file("custom-models");
        let abandoned = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&abandoned).unwrap();
        fs::write(abandoned.join("model.gguf"), b"partial").unwrap();
        let installed = root.join(format!("custom-{}", "a".repeat(64)));
        let other = root.join("other");
        let file = root.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&installed).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(&file, b"keep").unwrap();
        let library = Library::new(&home);
        assert!(abandoned.exists());
        library.discard_interrupted_imports();
        assert!(!abandoned.exists());
        assert!(installed.exists() && file.exists() && other.exists());
    }

    #[tokio::test]
    async fn invalid_imports_leave_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::new(&Home::at(tmp.path())));
        let local = LocalText::new(lib.clone());
        let path = tmp.path().join("test.gguf");
        fs::write(&path, b"GGUF").unwrap();
        let request =
            || Import::Location(serde_json::from_value(serde_json::json!({"path":path})).unwrap());
        assert!(lib.import(request(), &local).await.is_err());
        assert!(lib.custom.models().is_empty());
        assert_eq!(fs::read_dir(&lib.custom.root).unwrap().count(), 0);
        assert!(path.exists());
    }

    #[tokio::test]
    #[ignore = "requires SERVEMATE_TEST_COHERE_CONTEXT pointing to the dual-decoder GGUF"]
    async fn cohere_context_import_keeps_the_original_decoder() {
        use crate::speech::{Speech, SpeechRequest};
        use base64::Engine;

        let tmp = tempfile::tempdir().unwrap();
        let home = Home::at(tmp.path());
        let lib = Arc::new(Library::new(&home));
        let path = PathBuf::from(crate::config::env("TEST_COHERE_CONTEXT").unwrap());
        let source =
            Import::Location(serde_json::from_value(serde_json::json!({"path":path})).unwrap());
        let Imported::Added { id, .. } = lib
            .import(source, &LocalText::new(lib.clone()))
            .await
            .unwrap()
        else {
            panic!("Expected a local model");
        };
        let card = lib.model(&id, ModelKind::Speech).unwrap();
        assert!(card.vocabulary && card.token_times && card.language);
        let engine = Speech::new(lib);
        let clip = include_bytes!("../../resources/device-test/medium.wav");
        let reader = hound::WavReader::new(std::io::Cursor::new(clip)).unwrap();
        let samples: Vec<_> = reader
            .into_samples::<i16>()
            .flat_map(|s| s.unwrap().to_le_bytes())
            .collect();
        let hear = |language: Option<&str>, terms: &[&str]| {
            let request = SpeechRequest {
                model: id.clone(),
                audio: base64::engine::general_purpose::STANDARD.encode(&samples),
                token_times: true,
                language: language.map(String::from),
                vocabulary: terms.iter().map(|s| s.to_string()).collect(),
            };
            engine
                .transcribe(&request, &transcribe_cpp::CancelToken::new())
                .unwrap()
        };
        let original = hear(Some("en"), &[]);
        assert!(original.text.contains("Quilter"));
        let hinted = hear(Some("en"), &["Kwilter"]);
        assert!(hinted.text.contains("Kwilter"));
        assert!(hinted.words.iter().any(|w| w.text.contains("Kwilter")));
        assert_eq!(
            hear(Some("en"), &["<unk>", "bad;term", "Kwilter"]).text,
            hinted.text
        );
        assert_eq!(hear(Some("en"), &[]).text, original.text);
        assert_eq!(hear(Some("en"), &["<|endoftext|>"]).text, original.text);
        for language in [None, Some("de")] {
            assert_eq!(hear(language, &["Kwilter"]).text, hear(language, &[]).text);
        }
    }

    #[tokio::test]
    #[ignore = "requires SERVEMATE_TEST_TEXT_MODEL and SERVEMATE_TEST_SPEECH_MODEL"]
    async fn import_real_models() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Home::at(tmp.path());
        let lib = Arc::new(Library::new(&home));
        let local = LocalText::new(lib.clone());
        for (key, kind) in [
            ("TEST_TEXT_MODEL", ModelKind::Text),
            ("TEST_SPEECH_MODEL", ModelKind::Speech),
        ] {
            let path = PathBuf::from(crate::config::env(key).unwrap());
            let request = || {
                Import::Location(serde_json::from_value(serde_json::json!({"path":path})).unwrap())
            };
            let Imported::Added { id, kind: got, .. } =
                lib.import(request(), &local).await.unwrap()
            else {
                panic!()
            };
            assert_eq!(got, kind);
            let card = lib.model(&id, kind).unwrap();
            if let Some([prefix, suffix]) = &card.template {
                let raw = "um hey sam can we meet tomorrow at three";
                let reply = local
                    .complete(CompletionRequest {
                        model: id.clone(),
                        prompt: format!("{prefix}{raw}{suffix}"),
                        draft: Some(raw.into()),
                        max_tokens: 48,
                        stop: vec![],
                    })
                    .await
                    .unwrap();
                println!("Cleanup: {}", reply.text);
                assert!(reply.text.to_lowercase().contains("tomorrow"));
                local.unloaded(&id, || ()).await.unwrap();
            } else {
                let engine = crate::speech::Speech::new(lib.clone());
                let request = crate::speech::SpeechRequest {
                    model: id.clone(),
                    audio: "AAAA".repeat(10668),
                    token_times: false,
                    language: Some("en".into()),
                    vocabulary: vec![],
                };
                engine
                    .transcribe(&request, &transcribe_cpp::CancelToken::new())
                    .unwrap();
            }
            let reopened = Library::new(&home);
            reopened
                .installed(&reopened.model(&id, kind).unwrap())
                .unwrap();
            lib.remove(&id).unwrap();
            assert!(path.exists());
        }
    }
}
