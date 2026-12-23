//! The ChatGPT via Codex text provider: text-only cleanup through ServeMate's
//! isolated local Codex CLI ChatGPT subscription profile
//! (ephemeral, no tools or workspace access).
//!
//! Status reads never spawn a Codex process on every poll: missing binaries
//! and unsigned-in profiles return immediately without starting Codex, and a
//! signed-in probe is cached and refreshed explicitly after `/v1/codex/account`
//! actions, `POST /v1/text/check`, or a failed generation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use super::standby::Standby;
use super::{Action, ModelInfo, Problem, ProviderKind, ProviderStatus, TextError, TextRequest};
use crate::codex::{self, Probe, Status};
use crate::config::Settings;

pub use crate::codex::{ID, INSTALL_PAGE, MODEL, MODEL_NAME, NAME};

/// How long a successful signed-in probe is kept without asking Codex again.
const KNOWN_LIFETIME: Duration = Duration::from_secs(3600);
/// How long an unavailable probe rests before retrying on its own.
const RETRY_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Known {
    NotInstalled,
    SignedOut,
    Unavailable {
        account: Option<String>,
    },
    Ready {
        account: Option<String>,
        audio: bool,
        models: Vec<ModelInfo>,
    },
}

#[derive(Debug, Clone)]
struct Cached {
    at: Instant,
    known: Known,
}

pub struct Codex {
    settings: Arc<Settings>,
    known: Mutex<Option<Cached>>,
    warm: Standby<std::time::SystemTime, codex::Cleaner>,
}

impl Codex {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            known: Mutex::new(None),
            warm: Standby::new(),
        }
    }

    pub async fn status(&self) -> ProviderStatus {
        let known = self.known().await;
        let mut status = status_for(known);
        let config = self.settings.get().cloud;
        if status.ready {
            if let Some(model) = offered_model(&status.models, None, config.codex_model.as_deref())
            {
                status.default_model = Some(model.id.clone());
                status.effort = Some(config.effort_for(ID, model));
                status.fast = model.fast && config.fast_for(ID, &model.id);
            }
        }
        status
    }

    /// Updates cached readiness from an isolated `/v1/codex/account` action
    /// so status streams refresh without spawning a second Codex process.
    pub async fn note_probe(&self, probe: &Probe) {
        let known = known_from_probe(probe);
        *self.known.lock().await = Some(Cached {
            at: Instant::now(),
            known,
        });
    }

    /// Forgets the cached probe so the next status check asks Codex if needed.
    pub async fn check_again(&self) {
        self.stop_warm();
        *self.known.lock().await = None;
    }

    // A change of account invalidates the waiting process. Never read credentials.
    fn profile(&self) -> Option<std::time::SystemTime> {
        self.settings
            .home()
            .file("codex/auth.json")
            .metadata()
            .ok()?
            .modified()
            .ok()
    }

    pub fn warm(&self) {
        let Some(profile) = self.profile() else {
            return;
        };
        let settings = Arc::clone(&self.settings);
        self.warm.prepare(profile, true, async move {
            tokio::time::timeout(
                Duration::from_secs(12),
                codex::prepare_cleanup(settings.home()),
            )
            .await
            .ok()?
            .ok()
        });
    }

    pub fn stop_warm(&self) {
        self.warm.clear();
    }

    async fn take_prepared(&self) -> Result<Option<codex::Cleaner>, TextError> {
        let Some(profile) = self.profile() else {
            return Ok(None);
        };
        // Once taken, a preparation still starting is no longer in the slot
        // that sign-out clears. Check again before giving it any text.
        let waiting = self.warm.take(&profile).await;
        match self.profile() {
            Some(current) if current == profile => Ok(waiting),
            // Codex also rewrites its profile when refreshing a token.
            // Probe a fresh process before sending the dictation.
            Some(_) => Ok(None),
            None => Err(TextError::new(
                Problem::NotSignedIn,
                "Sign in to ChatGPT through Codex",
            )),
        }
    }

    async fn known(&self) -> Known {
        let mut guard = self.known.lock().await;
        // Fast local checks first: no process and no reading of auth files.
        if codex::program().is_none() {
            let known = Known::NotInstalled;
            *guard = Some(Cached {
                at: Instant::now(),
                known: known.clone(),
            });
            return known;
        }
        if !codex::has_sign_in(self.settings.home()) {
            let known = Known::SignedOut;
            *guard = Some(Cached {
                at: Instant::now(),
                known: known.clone(),
            });
            return known;
        }
        if let Some(cached) = guard.as_ref() {
            let lifetime = match cached.known {
                Known::Ready { .. } => KNOWN_LIFETIME,
                Known::Unavailable { .. } => RETRY_AFTER,
                Known::NotInstalled | Known::SignedOut => Duration::ZERO,
            };
            if cached.at.elapsed() < lifetime {
                return cached.known.clone();
            }
        }
        let known = match codex::probe_account(self.settings.home(), None).await {
            Ok(probe) => known_from_probe(&probe),
            Err(error) => {
                log::warn!("Codex is not available: {error}");
                Known::Unavailable { account: None }
            }
        };
        *guard = Some(Cached {
            at: Instant::now(),
            known: known.clone(),
        });
        known
    }

    pub async fn generate(&self, request: TextRequest) -> Result<super::GeneratedText, TextError> {
        let reply = tokio::time::timeout(Duration::from_secs(60), async {
            let started = Instant::now();
            let mut waiting = self.take_prepared().await?;
            let prepared = waiting.as_mut().is_some_and(codex::Cleaner::alive);
            // A prepared process already queried its account and models.
            // Without one, validate the request before starting a process.
            let status;
            let models = match waiting.as_ref() {
                Some(cleaner) if prepared => cleaner.models(),
                _ => {
                    status = self.status().await;
                    &status.models
                }
            };
            let prefs = self.settings.get().cloud;
            let info = offered_model(
                models,
                request.model.as_deref(),
                prefs.codex_model.as_deref(),
            )
            .ok_or_else(|| TextError::new(Problem::UnknownModel, "Unknown Codex model"))?;
            let effort = prefs.effort_for(ID, info);
            let fast = info.fast && prefs.fast_for(ID, &info.id);
            let model = info.id.clone();
            let cleaner = match waiting {
                Some(cleaner) if prepared => cleaner,
                _ => codex::prepare_cleanup(self.settings.home()).await?,
            };
            log::info!(
                "cleanup codex: prepared={prepared} fast={fast} setup_ms={}",
                started.elapsed().as_millis()
            );
            cleaner
                .clean(
                    &request.instructions,
                    &request.input,
                    &model,
                    effort,
                    fast,
                    request.result,
                )
                .await
        })
        .await
        .unwrap_or_else(|_| Err(codex::timed_out()));
        if let Err(error) = &reply {
            let mut guard = self.known.lock().await;
            match error.problem {
                Problem::NotInstalled => {
                    *guard = Some(Cached {
                        at: Instant::now(),
                        known: Known::NotInstalled,
                    });
                }
                Problem::NotSignedIn => {
                    *guard = Some(Cached {
                        at: Instant::now(),
                        known: Known::SignedOut,
                    });
                }
                _ => *guard = None,
            }
        }
        reply
    }
}

/// A specific request must never silently switch models. When choosing a
/// default, allow the first available model if an old preference disappeared.
fn offered_model<'a>(
    models: &'a [ModelInfo],
    requested: Option<&str>,
    saved: Option<&str>,
) -> Option<&'a ModelInfo> {
    if let Some(id) = requested.filter(|id| !id.is_empty()) {
        return models.iter().find(|m| m.id == id);
    }
    let selected = saved.unwrap_or(MODEL);
    models.iter().find(|m| m.id == selected).or(models.first())
}

fn known_from_probe(probe: &Probe) -> Known {
    match probe.text {
        Status::NotInstalled => Known::NotInstalled,
        Status::NotSignedIn => Known::SignedOut,
        Status::Unavailable => Known::Unavailable {
            account: probe.account.clone(),
        },
        Status::Ready => Known::Ready {
            audio: probe.audio == Status::Ready,
            models: probe.models.clone(),
            account: probe.account.clone(),
        },
    }
}

fn status_for(known: Known) -> ProviderStatus {
    let dictation_model = matches!(known, Known::Ready { audio: true, .. }).then_some(MODEL);
    let offered = match &known {
        Known::Ready { models, .. } => Some(models.clone()),
        _ => None,
    };
    let (problem, action, link, account) = match known {
        Known::NotInstalled => (
            Some(Problem::NotInstalled),
            Action::Install,
            Some(INSTALL_PAGE),
            None,
        ),
        Known::SignedOut => (Some(Problem::NotSignedIn), Action::SignIn, None, None),
        Known::Unavailable { account } => {
            (Some(Problem::Upstream), Action::CheckAgain, None, account)
        }
        Known::Ready { account, .. } => (None, Action::Use, None, account),
    };
    ProviderStatus {
        id: ID,
        name: NAME,
        kind: ProviderKind::Chat,
        ready: problem.is_none(),
        problem,
        action: Some(action),
        link,
        writing_style: true,
        result: true,
        account,
        models: offered.unwrap_or_else(|| {
            vec![ModelInfo {
                efforts: Vec::new(),
                id: MODEL.to_string(),
                name: MODEL_NAME.to_string(),
                fast: false,
            }]
        }),
        default_model: Some(MODEL.to_string()),
        dictation_model,
        fast: false,
        // Fast is part of the ChatGPT plan: any signed-in account may use it.
        fast_allowed: problem.is_none(),
        fast_refused: false,
        effort: None,
        version: None,
        latest_version: None,
        install: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;

    #[test]
    fn a_prepared_session_uses_the_requested_model_or_the_same_default_as_status() {
        let models = ["first", MODEL].map(|id| ModelInfo {
            id: id.into(),
            name: id.into(),
            fast: false,
            efforts: vec![],
        });
        let choose =
            |requested, saved| offered_model(&models, requested, saved).map(|m| m.id.as_str());
        assert_eq!(choose(None, None), Some(MODEL));
        assert_eq!(choose(None, Some("first")), Some("first"));
        assert_eq!(choose(Some(""), Some("retired")), Some("first"));
        assert_eq!(choose(Some(MODEL), Some("first")), Some(MODEL));
        assert_eq!(choose(Some("retired"), None), None);
        assert_eq!(offered_model(&[], None, None), None);
    }

    #[tokio::test]
    async fn sign_out_while_waiting_for_startup_stops_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let auth = home.file("codex/auth.json");
        std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
        std::fs::write(&auth, "{}").unwrap();
        let provider = Codex::new(Arc::new(Settings::open(home).unwrap()));
        provider
            .warm
            .prepare(provider.profile().unwrap(), true, async move {
                std::fs::remove_file(auth).unwrap();
                None
            });
        assert!(
            matches!(provider.take_prepared().await, Err(error) if error.problem == Problem::NotSignedIn)
        );
    }

    #[tokio::test]
    async fn a_token_refresh_during_startup_allows_a_fresh_process() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let auth = home.file("codex/auth.json");
        std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
        std::fs::write(&auth, "{}").unwrap();
        let provider = Codex::new(Arc::new(Settings::open(home).unwrap()));
        let before = provider.profile().unwrap();
        provider.warm.prepare(before, true, async move {
            std::fs::File::options()
                .write(true)
                .open(auth)
                .unwrap()
                .set_modified(before + Duration::from_secs(10))
                .unwrap();
            None
        });
        assert!(matches!(provider.take_prepared().await, Ok(None)));
        assert_ne!(provider.profile(), Some(before));
    }

    #[tokio::test]
    #[ignore = "uses the selected ServeMate profile and two real Codex cleanup requests"]
    async fn cold_and_prepared_cleanup_with_installed_codex() {
        let home = Home::at(std::env::var_os("SERVEMATE_HOME").expect("set SERVEMATE_HOME"));
        assert!(codex::has_sign_in(&home));
        let provider = Codex::new(Arc::new(Settings::open(home).unwrap()));
        for prepare in [false, true] {
            if prepare {
                provider.warm();
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let request = TextRequest {
                model: Some(MODEL.into()),
                instructions: { let words = crate::text::chat_instructions::built_in(); format!("{}\n\n{}", words.base, words.casual) },
                input: "<dictation>\ncan you uh send me the notes from monday when you get a chance\n</dictation>".into(),
                result: false,
            };
            let started = Instant::now();
            let crate::text::Reply::Text(reply) = provider.generate(request).await.unwrap().reply
            else {
                panic!("a cleanup is text");
            };
            println!("prepare={prepare} cleanup={:?}", started.elapsed());
            assert!(
                reply.contains("<cleaned>")
                    && reply.contains("Monday")
                    && reply.contains("</cleaned>")
            );
        }
    }

    #[tokio::test]
    async fn unsigned_in_profile_reports_not_ready_without_spawning_codex() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(Home::at(dir.path())).unwrap());
        let provider = Codex::new(settings);
        let status = provider.status().await;
        assert_eq!(status.id, ID);
        assert_eq!(status.name, NAME);
        assert_eq!(status.kind, ProviderKind::Chat);
        assert!(!status.ready);
        assert!(status.writing_style);
        assert_eq!(status.default_model.as_deref(), Some(MODEL));
        assert_eq!(status.effort, None);
        assert!(matches!(
            status.action,
            Some(Action::Install) | Some(Action::SignIn)
        ));
    }

    #[tokio::test]
    async fn note_probe_refreshes_cached_status_without_reprobing() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let settings = Arc::new(Settings::open(home.clone()).unwrap());
        let provider = Codex::new(settings);

        // Even with a dummy auth file present, seeded cache is reused without running Codex.
        let auth = home.file("codex/auth.json");
        std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
        std::fs::write(&auth, "{}").unwrap();
        provider
            .note_probe(&Probe {
                models: vec![],
                audio: Status::Unavailable,
                text: Status::Ready,
                account: Some("owner@example.com".into()),
            })
            .await;

        let status = provider.status().await;
        if codex::program().is_some() {
            assert!(status.ready);
            assert_eq!(status.dictation_model, None);
            assert_eq!(status.action, Some(Action::Use));
            assert_eq!(status.account.as_deref(), Some("owner@example.com"));
        } else {
            assert_eq!(status.action, Some(Action::Install));
        }

        // Removing the auth file immediately drops readiness on the next check without spawning.
        std::fs::remove_file(&auth).unwrap();
        let status = provider.status().await;
        assert!(!status.ready);
        if codex::program().is_some() {
            assert_eq!(status.action, Some(Action::SignIn));
            assert_eq!(status.problem, Some(Problem::NotSignedIn));
        }
    }

    #[tokio::test]
    async fn generate_rejects_unknown_model_and_unsigned_in_profile() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(Home::at(dir.path())).unwrap());
        let provider = Codex::new(settings);

        let wrong_model = provider
            .generate(TextRequest {
                instructions: "Clean.".into(),
                input: "hello".into(),
                model: Some("gpt-5".into()),
                result: false,
            })
            .await
            .unwrap_err();
        assert_eq!(wrong_model.problem, Problem::UnknownModel);

        let missing_auth = provider
            .generate(TextRequest {
                instructions: "Clean.".into(),
                input: "hello".into(),
                model: None,
                result: false,
            })
            .await
            .unwrap_err();
        assert!(matches!(
            missing_auth.problem,
            Problem::NotInstalled | Problem::NotSignedIn
        ));
    }
}
