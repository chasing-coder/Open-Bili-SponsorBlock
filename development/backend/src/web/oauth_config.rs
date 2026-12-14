use std::{
    ffi::OsString,
    io,
    sync::{Arc, Mutex},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use toml_edit::Item;

use super::PublicUrl;
use crate::{
    access::random_secret,
    api::ApiError,
    settings::{self, ConfigFile, OAuthClient, OAuthOptions},
};

#[derive(Clone)]
pub struct Config {
    pub(super) python: OsString,
    file: ConfigFile,
    oauth: Arc<Mutex<Arc<OAuthSnapshot>>>,
}

pub(super) struct OAuthSnapshot {
    pub public: Option<PublicUrl>,
    pub options: OAuthOptions,
    file_backed: bool,
    revision: String,
}

impl Config {
    pub fn load(
        python: OsString,
        file: ConfigFile,
        options: Option<OAuthOptions>,
    ) -> Result<Self, ApiError> {
        let file_backed = options.is_some();
        let oauth = OAuthSnapshot::load(options.unwrap_or_else(OAuthOptions::legacy), file_backed)?;
        Ok(Self {
            python,
            file,
            oauth: Arc::new(Mutex::new(Arc::new(oauth))),
        })
    }

    pub(super) fn snapshot(&self) -> Arc<OAuthSnapshot> {
        self.oauth.lock().expect("OAuth settings lock").clone()
    }

    pub(crate) fn oauth_view(&self) -> OAuthView {
        self.snapshot().view()
    }

    pub(crate) fn save_oauth(&self, form: OAuthForm) -> Result<OAuthView, ApiError> {
        let mut current = self.oauth.lock().expect("OAuth settings lock");
        if form.revision != current.revision {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "OAuth settings changed; reload the form",
            ));
        }
        let next = OAuthSnapshot::load(
            OAuthOptions {
                public_url: form.public_url.trim().to_owned(),
                github: form.github.apply(&current.options.github),
                google: form.google.apply(&current.options.google),
            },
            true,
        )?;
        self.file
            .edit(|document, options| {
                if options.oauth.as_ref() != current.file_backed.then_some(&current.options) {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "OAuth settings changed on disk",
                    ));
                }
                document["oauth"] = Item::Table(settings::table(&next.options)?);
                Ok(())
            })
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    ApiError(
                        StatusCode::CONFLICT,
                        "OAuth settings changed on disk; restart the service",
                    )
                } else {
                    ApiError::internal(format_args!("could not save OAuth settings: {error}"))
                }
            })?;
        let view = next.view();
        *current = Arc::new(next);
        Ok(view)
    }
}

impl OAuthSnapshot {
    fn load(options: OAuthOptions, file_backed: bool) -> Result<Self, ApiError> {
        let public = if options.public_url.is_empty() {
            None
        } else {
            Some(PublicUrl::parse(&options.public_url)?)
        };
        for (client, message) in [
            (
                &options.github,
                "GitHub OAuth requires a valid Client ID and Client Secret",
            ),
            (
                &options.google,
                "Google OAuth requires a valid Client ID and Client Secret",
            ),
        ] {
            if (client.enabled && (client.client_id.is_empty() || client.client_secret.is_empty()))
                || [&client.client_id, &client.client_secret]
                    .into_iter()
                    .any(|value| {
                        value.len() > 1024
                            || value.chars().any(|c| c.is_control() || c.is_whitespace())
                    })
            {
                return Err(ApiError(StatusCode::BAD_REQUEST, message));
            }
        }
        if public.is_none() && (options.github.enabled || options.google.enabled) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "OAuth requires a public service URL",
            ));
        }
        Ok(Self {
            public,
            options,
            file_backed,
            revision: random_secret(),
        })
    }

    pub fn provider(&self, name: &str) -> Result<(&PublicUrl, &OAuthClient), ApiError> {
        let client = match name {
            "github" => Some(&self.options.github),
            "google" => Some(&self.options.google),
            _ => None,
        };
        self.public
            .as_ref()
            .zip(client.filter(|client| client.enabled))
            .ok_or(ApiError(
                StatusCode::NOT_FOUND,
                "login provider is unavailable",
            ))
    }

    fn view(&self) -> OAuthView {
        let client = |name: &str, client: &OAuthClient| OAuthClientView {
            enabled: client.enabled,
            client_id: client.client_id.clone(),
            has_secret: !client.client_secret.is_empty(),
            callback_url: self.public.as_ref().map(|base| base.callback(name)),
        };
        OAuthView {
            public_url: self
                .public
                .as_ref()
                .map_or_else(String::new, |base| base.base.clone()),
            github: client("github", &self.options.github),
            google: client("google", &self.options.google),
            revision: self.revision.clone(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct OAuthView {
    public_url: String,
    github: OAuthClientView,
    google: OAuthClientView,
    revision: String,
}

#[derive(Serialize)]
struct OAuthClientView {
    enabled: bool,
    client_id: String,
    has_secret: bool,
    callback_url: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct OAuthForm {
    revision: String,
    public_url: String,
    github: OAuthClientForm,
    google: OAuthClientForm,
}

#[derive(Deserialize)]
struct OAuthClientForm {
    enabled: bool,
    client_id: String,
    #[serde(default)]
    client_secret: String,
}

impl OAuthClientForm {
    fn apply(self, previous: &OAuthClient) -> OAuthClient {
        let client_id = self.client_id.trim().to_owned();
        let client_secret = self.client_secret.trim();
        let client_secret = if client_secret.is_empty() && client_id == previous.client_id {
            previous.client_secret.clone()
        } else {
            client_secret.to_owned()
        };
        OAuthClient {
            enabled: self.enabled,
            client_id,
            client_secret,
        }
    }
}
