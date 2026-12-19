//! Automatic styling, as the server keeps it: whether it is on, the writing
//! style of each category, and the apps and websites the apps
//! dictated in, with the owner's choice of category for some of them.
//!
//! The server only keeps these. Which category a place counts as, and which
//! style a dictation gets, is decided in the apps: a place comes with
//! the app's guess of its category. Only a website's host name ever names
//! it, never its full address.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::problem::{Problem, ServerError};

/// The categories, as the apps name them. The style of `everything_else`
/// is the writing style (`writing_style` in the settings).
pub const CATEGORIES: [&str; 4] = ["email", "work_chat", "personal_chat", "everything_else"];

/// The places kept from this run: enough for every app and website a person
/// uses. The oldest go first.
const SEEN_LIMIT: usize = 200;

/// The writing style of each category but Everything else: a name
/// the app chose, or `None` for the app's own default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryStyles {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub work_chat: Option<String>,
    #[serde(default)]
    pub personal_chat: Option<String>,
}

impl CategoryStyles {
    /// The styles with `change`'s on top: an absent one stays, an empty one
    /// goes back to the app's default.
    pub fn changed(&self, change: CategoryStyles) -> Self {
        let pick = |kept: &Option<String>, asked: Option<String>| match asked {
            None => kept.clone(),
            Some(asked) => Some(asked.trim().to_string()).filter(|style| !style.is_empty()),
        };
        Self {
            email: pick(&self.email, change.email),
            work_chat: pick(&self.work_chat, change.work_chat),
            personal_chat: pick(&self.personal_chat, change.personal_chat),
        }
    }
}

/// An app or website the apps dictated in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// `app:` and the app's own identifier, or `site:` and a host name.
    pub id: String,
    pub name: String,
    /// The app's guess of the category.
    pub guess: String,
}

impl Place {
    /// The place, when it is one the server keeps: a website by its host
    /// name only, also as its name, and a category it knows.
    pub fn checked(mut self) -> Result<Self, ServerError> {
        let bad = |message: &str| Err(ServerError::new(Problem::BadRequest, message));
        let named = match (self.id.strip_prefix("app:"), self.id.strip_prefix("site:")) {
            (Some(app), _) => !app.is_empty(),
            (_, Some(host)) => {
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
            }
            _ => false,
        };
        if !named || self.id.len() > 300 {
            return bad("id must be app: and an app, or site: and a host name");
        }
        if self.name.trim().is_empty() || self.name.len() > 200 {
            return bad("name must name the place");
        }
        if !CATEGORIES.contains(&self.guess.as_str()) {
            return bad("guess must be a category");
        }
        if let Some(host) = self.id.strip_prefix("site:") {
            self.name = host.to_string();
        }
        Ok(self)
    }
}

/// A place with the owner's choice of category: what the settings keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChosenPlace {
    #[serde(flatten)]
    pub place: Place,
    pub category: String,
}

/// A place as the status shows it: with the owner's choice, when made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShownPlace {
    #[serde(flatten)]
    pub place: Place,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chosen: Option<String>,
}

/// The places dictated in since the server started. Only the owner's choices
/// are saved; this list starts empty with each run.
#[derive(Default)]
pub struct Seen(Mutex<Vec<Place>>);

impl Seen {
    /// Notes a place dictated in, and says whether the list changed.
    pub fn note(&self, place: Place) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = seen.iter_mut().find(|known| known.id == place.id) {
            let changed = *known != place;
            *known = place;
            return changed;
        }
        seen.push(place);
        if seen.len() > SEEN_LIMIT {
            seen.remove(0);
        }
        true
    }

    pub fn find(&self, id: &str) -> Option<Place> {
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        seen.iter().find(|place| place.id == id).cloned()
    }

    /// Every place to show: those dictated in, then those chosen in an
    /// earlier run.
    pub fn shown(&self, chosen: &[ChosenPlace]) -> Vec<ShownPlace> {
        let seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let choice = |id: &str| {
            chosen
                .iter()
                .find(|kept| kept.place.id == id)
                .map(|kept| kept.category.clone())
        };
        let mut shown: Vec<ShownPlace> = seen
            .iter()
            .map(|place| ShownPlace {
                chosen: choice(&place.id),
                place: place.clone(),
            })
            .collect();
        for kept in chosen {
            if !seen.iter().any(|place| place.id == kept.place.id) {
                shown.push(ShownPlace {
                    place: kept.place.clone(),
                    chosen: Some(kept.category.clone()),
                });
            }
        }
        shown
    }
}

/// The owner's choice for one place: a category, or `None` to go back to
/// the app's guess.
#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    pub id: String,
    pub category: Option<String>,
}

/// The saved choices with `choice` made. `place` is the place it is for, as
/// it was last seen or saved.
pub fn choose(
    chosen: &mut Vec<ChosenPlace>,
    place: Option<Place>,
    choice: Choice,
) -> Result<(), ServerError> {
    if let Some(category) = choice.category.as_deref() {
        if !CATEGORIES.contains(&category) {
            return Err(ServerError::new(
                Problem::BadRequest,
                "category must be a category",
            ));
        }
    }
    let Some(place) = place else {
        return Err(ServerError::new(
            Problem::BadRequest,
            "no app or website was dictated in with that id",
        ));
    };
    chosen.retain(|kept| kept.place.id != choice.id);
    if let Some(category) = choice.category {
        chosen.push(ChosenPlace { place, category });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(id: &str, guess: &str) -> Place {
        Place {
            id: id.into(),
            name: id.into(),
            guess: guess.into(),
        }
    }

    #[test]
    fn a_place_is_kept_only_by_its_host_name_and_a_known_guess() {
        assert!(place("site:mail.google.com", "email").checked().is_ok());
        assert!(place("app:com.apple.mail", "email").checked().is_ok());
        // A website is named by its host, whatever name came with it.
        let named = Place {
            name: "https://mail.google.com/mail/u/0".into(),
            ..place("site:mail.google.com", "email")
        };
        assert_eq!(named.checked().unwrap().name, "mail.google.com");
        for wrong in [
            place("site:mail.google.com/mail/u/0", "email"),
            place("site:https:", "email"),
            place("mail.google.com", "email"),
            place("app:", "email"),
            place("app:slack.exe", "other"),
        ] {
            assert!(wrong.checked().is_err());
        }
    }

    #[test]
    fn only_the_owners_choices_are_kept_and_automatic_removes_one() {
        let seen = Seen::default();
        assert!(seen.note(place("app:slack.exe", "work_chat")));
        assert!(!seen.note(place("app:slack.exe", "work_chat")));
        let mut chosen = Vec::new();
        let choice = |category: Option<&str>| Choice {
            id: "app:slack.exe".into(),
            category: category.map(Into::into),
        };
        choose(
            &mut chosen,
            seen.find("app:slack.exe"),
            choice(Some("email")),
        )
        .unwrap();
        assert_eq!(chosen.len(), 1);
        assert_eq!(seen.shown(&chosen)[0].chosen.as_deref(), Some("email"));
        // A choice from an earlier run shows before the place is used again.
        assert_eq!(Seen::default().shown(&chosen)[0].place.id, "app:slack.exe");
        choose(&mut chosen, seen.find("app:slack.exe"), choice(None)).unwrap();
        assert!(chosen.is_empty());
        assert_eq!(seen.shown(&chosen)[0].chosen, None);
        // A place never dictated in, or a category the server does not know.
        assert!(choose(&mut chosen, None, choice(Some("email"))).is_err());
        assert!(choose(&mut chosen, seen.find("app:slack.exe"), choice(Some("x"))).is_err());
    }

    #[test]
    fn a_style_change_keeps_what_it_leaves_out() {
        let kept = CategoryStyles {
            email: Some("formal".into()),
            work_chat: Some("semi_casual".into()),
            personal_chat: None,
        };
        let changed = kept.changed(CategoryStyles {
            work_chat: Some(String::new()),
            personal_chat: Some("formal".into()),
            ..CategoryStyles::default()
        });
        assert_eq!(
            changed,
            CategoryStyles {
                email: Some("formal".into()),
                work_chat: None,
                personal_chat: Some("formal".into()),
            }
        );
    }
}
